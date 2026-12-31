//! Client multi-profile and server configuration management.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::CliError;

/// Default environment variable name for bearer tokens.
pub const DEFAULT_TOKEN_ENV: &str = "GESANG_TOKEN";

/// Multi-profile client configuration stored at `~/.config/gesang/config.toml` or `GESANG_CONFIG`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ClientConfig {
    /// Active profile used when `--profile` is omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_profile: Option<String>,
    /// Named deployment profiles.
    #[serde(default)]
    pub profiles: BTreeMap<String, ProfileConfig>,
}

/// Connection settings for one remote or local `gesang` deployment.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProfileConfig {
    /// Base HTTP or HTTPS endpoint URL.
    pub endpoint: String,
    /// Logical agent UUID bound to this profile.
    pub agent_id: String,
    /// Environment variable holding the bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    /// File path holding the bearer token (`0600` recommended).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_file: Option<PathBuf>,
    /// Explicitly permit plaintext `http://` for loopback development endpoints.
    #[serde(default)]
    pub allow_insecure_local: bool,
}

/// Server configuration written by `gesang init` and consumed by `gesang serve` and `gesang doctor`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Storage backend and encryption key configuration.
    pub storage: StorageConfig,
    /// Owner identity and bearer token configuration.
    pub auth: AuthConfig,
    /// HTTP server bind and static frontend settings.
    pub server: HttpServerConfig,
    /// Kernel timing and runtime driver settings.
    pub runtime: RuntimeConfig,
}

/// Storage configuration for `gesang serve`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StorageConfig {
    /// SQLite database file path.
    pub sqlite_path: PathBuf,
    /// Path to the 32-byte payload encryption key file.
    pub payload_key_file: PathBuf,
    /// Path to the 32-byte control key file.
    pub control_key_file: PathBuf,
}

/// Optional external OIDC issuer override (disables built-in `/oauth/*` advertisement when set).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExternalOidcConfig {
    /// External issuer URL.
    pub issuer: String,
    /// External authorization endpoint URL.
    pub authorization_endpoint: String,
    /// External token endpoint URL.
    pub token_endpoint: String,
    /// Public client identifier registered with the external issuer.
    pub client_id: String,
    /// Registered callback URI.
    pub redirect_uri: String,
    /// Required OAuth scopes.
    pub scopes: Vec<String>,
}

/// Optional push delivery configuration (defaults to UnifiedPush over local `ntfy`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PushConfig {
    /// Provider kind (`unified_push` or `fcm`).
    pub provider: String,
    /// Default endpoint URL (for example `http://127.0.0.1:8090` for local `ntfy`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Allowed UnifiedPush origins (scheme + host + optional port).
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Explicitly permit loopback `http://127.0.0.1` / `localhost` / `[::1]` (dev/test only).
    #[serde(default)]
    pub allow_insecure_local: bool,
    /// Optional FCM endpoint URL override when `provider = "fcm"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fcm_endpoint: Option<String>,
    /// Optional FCM project ID when `provider = "fcm"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fcm_project_id: Option<String>,
    /// Optional FCM bearer credential file path when `provider = "fcm"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fcm_token_file: Option<PathBuf>,
}

/// Authentication configuration for `gesang serve`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthConfig {
    /// Verified identity issuer bound to the local owner.
    pub issuer: String,
    /// Verified identity subject bound to the local owner.
    pub subject: String,
    /// Path to the owner bearer token file.
    pub token_file: PathBuf,
    /// Optional engine RPC bearer token file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_token_file: Option<PathBuf>,
    /// Optional external OIDC provider settings; when omitted, built-in PKCE `S256` issuer is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_oidc: Option<ExternalOidcConfig>,
}

/// HTTP listener configuration for `gesang serve`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HttpServerConfig {
    /// Socket bind address (for example `127.0.0.1:8787`).
    pub bind: String,
    /// Loopback-only internal listener bind address for `/internal/v1/*` and `/jobs/v1/*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal_bind: Option<String>,
    /// Public issuer URI advertised in `/.well-known/gesang-configuration`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_issuer: Option<String>,
    /// Optional push delivery configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<PushConfig>,
    /// Optional built static web console directory served as SPA fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_dir: Option<PathBuf>,
}

/// Supported runtime driver backends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DriverKind {
    /// Direct single-host execution process driver (`LocalProcessRuntimeProvider`).
    Process,
    /// Single-machine container or `bwrap` driver (`LocalRuntimeProvider`).
    Local,
    /// Kubernetes REST API driver (`KubernetesRuntimeProvider`).
    Kubernetes,
}

/// Runtime coordination policy and driver configuration.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeConfig {
    /// Selected runtime driver.
    pub driver: DriverKind,
    /// Controller lease duration in milliseconds.
    pub lease_ms: i64,
    /// Delivery lease duration in milliseconds.
    pub delivery_lease_ms: i64,
    /// Retry delay in milliseconds after uncertain outcomes.
    pub retry_delay_ms: i64,
    /// Recovery loop interval in milliseconds.
    pub recovery_interval_ms: i64,
    /// Optional idle scale-to-zero threshold in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_reclaim_after_ms: Option<i64>,
    /// Direct process driver settings when `driver = "process"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<ProcessDriverConfig>,
    /// Optional HTTP sandbox command worker used by the embedded `chopin-job-broker`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<WorkerConfig>,
    /// Local driver settings when `driver = "local"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<LocalDriverConfig>,
    /// Kubernetes driver settings when `driver = "kubernetes"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kubernetes: Option<KubernetesDriverConfig>,
}

/// Configuration for an external HTTP sandbox command worker backing `chopin-job-broker`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkerConfig {
    /// Base HTTP or HTTPS URL of the worker control endpoint (for example `https://worker.internal/jobs/`).
    pub url: String,
    /// Immutable worker identifier validated on every response.
    pub worker_id: uuid::Uuid,
    /// Path to the bearer token file authenticating control requests to the worker.
    pub bearer_token_file: PathBuf,
    /// Optional PEM CA certificate bundle for verifying the worker TLS certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_pem_file: Option<PathBuf>,
    /// Explicitly allow plaintext `http://` only for loopback endpoints (`127.0.0.1`, `localhost`, `[::1]`).
    #[serde(default)]
    pub allow_insecure_local: bool,
    /// Maximum bytes accepted in one worker control response.
    #[serde(default = "default_worker_response_bytes")]
    pub response_bytes: usize,
    /// Retry backoff hint in milliseconds when a worker outcome is unknown.
    #[serde(default = "default_worker_retry_after_ms")]
    pub retry_after_ms: u64,
    /// Per-request HTTP timeout in milliseconds.
    #[serde(default = "default_worker_request_timeout_ms")]
    pub request_timeout_ms: u64,
}

fn default_worker_response_bytes() -> usize {
    1024 * 1024
}
fn default_worker_retry_after_ms() -> u64 {
    1_000
}
fn default_worker_request_timeout_ms() -> u64 {
    10_000
}

/// Model provider and identifier pair passed to the execution runtime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRefConfig {
    /// Provider identifier (for example `anthropic`, `openai`, or a custom `models.json` provider).
    pub provider: String,
    /// Model identifier within that provider.
    pub model_id: String,
}

/// Configuration for the direct single-host execution process driver.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcessDriverConfig {
    /// Node.js executable name or path.
    pub node_bin: String,
    /// Path to the execution CLI entrypoint script (`dist/bin.js`).
    pub chopin_entry: PathBuf,
    /// Optional path to the encrypted SQLite native module.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_module: Option<PathBuf>,
    /// Host directory storing isolated per-owner/per-agent volumes and homes (`0700`).
    pub workspace_root: PathBuf,
    /// Encrypted store writer queue capacity.
    #[serde(default = "default_queue_capacity")]
    pub queue_capacity: u32,
    /// Goal retry backoff in milliseconds.
    #[serde(default = "default_goal_retry_after_ms")]
    pub goal_retry_after_ms: u64,
    /// Encrypted vault sync interval in milliseconds.
    #[serde(default = "default_vault_sync_ms")]
    pub vault_sync_ms: u64,
    /// Graceful `SIGTERM` wait timeout in milliseconds before escalating to `SIGKILL`.
    #[serde(default = "default_stop_timeout_ms")]
    pub stop_timeout_ms: u64,
    /// Optional default execution model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<ModelRefConfig>,
    /// Optional independent review model (defaults to `default_model` when configured).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_model: Option<ModelRefConfig>,
    /// Optional allowlist of permitted models.
    #[serde(default)]
    pub allowed_models: Vec<ModelRefConfig>,
    /// Allow client-configured MCP servers inside the execution runtime.
    #[serde(default)]
    pub allow_client_mcp: bool,
    /// Enable owner-supplied personal model credentials claimed over the private control plane.
    #[serde(default)]
    pub personal_models: bool,
    /// Enable the runtime's durable 7x24 RSI loop.
    #[serde(default = "default_true")]
    pub rsi_enabled: bool,
    /// Optional RSI interval in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rsi_interval_ms: Option<u64>,
    /// Optional RSI initial delay in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rsi_initial_delay_ms: Option<u64>,
    /// Optional RSI busy retry delay in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rsi_busy_retry_ms: Option<u64>,
    /// Policy revision string attached to local job broker requests.
    #[serde(default = "default_jobs_policy_revision")]
    pub jobs_policy_revision: String,
    /// Allow inheriting host environment variables inside brokered command jobs.
    #[serde(default)]
    pub jobs_inherit_env: bool,
}

fn default_queue_capacity() -> u32 {
    8
}
fn default_goal_retry_after_ms() -> u64 {
    500
}
fn default_vault_sync_ms() -> u64 {
    60_000
}
fn default_stop_timeout_ms() -> u64 {
    5_000
}
fn default_true() -> bool {
    true
}
fn default_jobs_policy_revision() -> String {
    "local-v1".to_owned()
}

/// Configuration for the local runtime driver.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalDriverConfig {
    /// Local executor backend: `docker`, `podman`, or `bwrap`.
    pub executor: String,
    /// Container image reference or `bwrap` rootfs path.
    pub image: String,
    /// Entrypoint executable and arguments.
    pub command: Vec<String>,
    /// Host directory storing persistent workspace volumes.
    pub workspace_root: PathBuf,
    /// Port exposed by the execution service inside the runtime.
    pub service_port: u16,
}

/// Configuration for the Kubernetes runtime driver.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KubernetesDriverConfig {
    /// Kubernetes API server base URL.
    pub api_server: String,
    /// Target namespace for Pods and PVCs.
    pub namespace: String,
    /// Path to the Kubernetes ServiceAccount/Bearer token file.
    pub bearer_token_file: PathBuf,
    /// Optional path to a PEM CA certificate bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_pem_file: Option<PathBuf>,
    /// Runtime class profile: `native`, `gvisor`, `kata`, or `nitro`.
    pub runtime_class_kind: String,
    /// Optional Kubernetes `RuntimeClass` name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_class_name: Option<String>,
    /// Whether `native` uses Kubernetes user namespaces (`hostUsers: false`).
    #[serde(default)]
    pub user_namespaces: bool,
    /// Container image reference.
    pub image: String,
    /// Entrypoint executable and arguments.
    pub command: Vec<String>,
    /// Optional Kubernetes `StorageClass` name for `ReadWriteOncePod` PVCs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class_name: Option<String>,
    /// Requested persistent workspace volume size (for example `"10Gi"`).
    pub pvc_size: String,
    /// Service port exposed by the runtime container.
    pub service_port: u16,
    /// Per-request Kubernetes API timeout in milliseconds.
    pub request_timeout_ms: u64,
}

/// Resolves the client config file path from `--config`, `GESANG_CONFIG`, or `~/.config/gesang/config.toml`.
pub fn resolve_client_config_path(explicit: Option<&Path>) -> Result<PathBuf, CliError> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    if let Ok(env_path) = std::env::var("GESANG_CONFIG")
        && !env_path.trim().is_empty()
    {
        return Ok(PathBuf::from(env_path));
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Ok(PathBuf::from(xdg).join("gesang").join("config.toml"));
    }
    let home = std::env::var("HOME").map_err(|_| {
        CliError::InvalidArgument(
            "cannot determine home directory; set GESANG_CONFIG or pass --config".into(),
        )
    })?;
    Ok(PathBuf::from(home)
        .join(".config")
        .join("gesang")
        .join("config.toml"))
}

/// Loads the client multi-profile config, returning an empty config if the file does not exist.
pub fn load_client_config(path: &Path) -> Result<ClientConfig, CliError> {
    match fs::read_to_string(path) {
        Ok(raw) => toml::from_str(&raw).map_err(|err| CliError::Toml(err.to_string())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(ClientConfig::default()),
        Err(source) => Err(CliError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Saves the client multi-profile config with owner-only permissions (`0600` on Unix).
pub fn save_client_config(path: &Path, config: &ClientConfig) -> Result<(), CliError> {
    let encoded = toml::to_string_pretty(config).map_err(|err| CliError::Toml(err.to_string()))?;
    write_secret_file(path, encoded.as_bytes())
}

/// Loads a server configuration from `path`.
pub fn load_server_config(path: &Path) -> Result<ServerConfig, CliError> {
    let raw = fs::read_to_string(path).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            CliError::ConfigNotFound(path.to_path_buf())
        } else {
            CliError::Io {
                path: path.to_path_buf(),
                source,
            }
        }
    })?;
    toml::from_str(&raw).map_err(|err| CliError::Toml(err.to_string()))
}

/// Writes a server configuration to `path`.
pub fn write_server_config(path: &Path, config: &ServerConfig) -> Result<(), CliError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| CliError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let encoded = toml::to_string_pretty(config).map_err(|err| CliError::Toml(err.to_string()))?;
    fs::write(path, encoded).map_err(|source| CliError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Writes secret material to `path` atomically, enforcing `0600` permissions on Unix.
pub fn write_secret_file(path: &Path, contents: &[u8]) -> Result<(), CliError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| CliError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|source| {
                CliError::Io {
                    path: parent.to_path_buf(),
                    source,
                }
            })?;
        }
    }
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut nonce = [0_u8; 8];
        getrandom::fill(&mut nonce).map_err(|_| CliError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::other("secure randomness unavailable"),
        })?;
        let tmp_name = format!(
            ".{}.tmp.{:x}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("secret"),
            u64::from_le_bytes(nonce)
        );
        let tmp_path = path.with_file_name(tmp_name);
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|source| CliError::Io {
                path: tmp_path.clone(),
                source,
            })?;
        file.write_all(contents).map_err(|source| CliError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| CliError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        drop(file);
        fs::rename(&tmp_path, path).map_err(|source| CliError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    #[cfg(not(unix))]
    {
        fs::write(path, contents).map_err(|source| CliError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

/// Reads a trimmed secret string from `path` into zeroizing memory.
pub fn read_secret_file(path: &Path) -> Result<Zeroizing<String>, CliError> {
    let raw = fs::read_to_string(path).map_err(|source| CliError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() {
        return Err(CliError::InvalidArgument(format!(
            "secret file {} is empty",
            path.display()
        )));
    }
    Ok(Zeroizing::new(trimmed))
}

/// Resolves a bearer token from an optional environment variable or file path.
pub fn resolve_token(
    token_env: Option<&str>,
    token_file: Option<&Path>,
) -> Result<Zeroizing<String>, CliError> {
    if let Some(path) = token_file {
        return read_secret_file(path);
    }
    let var_name = token_env.unwrap_or(DEFAULT_TOKEN_ENV);
    let value = std::env::var(var_name).map_err(|_| {
        CliError::InvalidArgument(format!(
            "bearer token environment variable {var_name} is not set"
        ))
    })?;
    let trimmed = value.trim().to_owned();
    if trimmed.is_empty() {
        return Err(CliError::InvalidArgument(format!(
            "bearer token environment variable {var_name} is empty"
        )));
    }
    Ok(Zeroizing::new(trimmed))
}

/// Returns `true` when `endpoint` targets a loopback `http://` address.
#[must_use]
pub fn is_loopback_http(endpoint: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(endpoint) else {
        return false;
    };
    url.scheme() == "http"
        && matches!(
            url.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
        )
}

/// Checks whether a secret file has overly permissive Unix group/world bits.
#[must_use]
pub fn has_restrictive_permissions(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let Ok(meta) = fs::metadata(path) else {
            return false;
        };
        meta.permissions().mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        path.exists()
    }
}
