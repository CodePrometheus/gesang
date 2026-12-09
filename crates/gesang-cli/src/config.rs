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
    /// SQLite database file path (used when `postgres_url_env` is unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sqlite_path: Option<PathBuf>,
    /// Environment variable containing a PostgreSQL connection string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgres_url_env: Option<String>,
    /// Path to the 32-byte payload encryption key file.
    pub payload_key_file: PathBuf,
    /// Path to the 32-byte control key file.
    pub control_key_file: PathBuf,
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
}

/// HTTP listener and static asset configuration for `gesang serve`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HttpServerConfig {
    /// Socket bind address (for example `127.0.0.1:8787`).
    pub bind: String,
    /// Optional static frontend directory (for example `apps/web/dist`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_dir: Option<PathBuf>,
    /// Public issuer URI advertised in `/.well-known/gesang-configuration`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_issuer: Option<String>,
}

/// Supported runtime driver backends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DriverKind {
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
    /// Local driver settings when `driver = "local"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<LocalDriverConfig>,
    /// Kubernetes driver settings when `driver = "kubernetes"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kubernetes: Option<KubernetesDriverConfig>,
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

/// Writes secret material to `path`, enforcing `0600` permissions on Unix.
pub fn write_secret_file(path: &Path, contents: &[u8]) -> Result<(), CliError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| CliError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .map_err(|source| CliError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        file.write_all(contents).map_err(|source| CliError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|source| {
            CliError::Io {
                path: path.to_path_buf(),
                source,
            }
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
