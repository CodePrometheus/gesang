//! Secure local persistence for node credentials and loopback hook endpoints.

use std::{
    fs,
    path::{Path, PathBuf},
};

use gesang_api::NodeOs;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::error::{NodeError, Result};

/// Stored node credentials written by `gesang-node enroll` with `0600` permissions on Unix.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeCredentials {
    /// Hub-assigned node identifier.
    pub node_id: Uuid,
    /// Revocable per-node bearer token (never logged).
    #[serde(with = "zeroizing_serde")]
    pub node_token: Zeroizing<String>,
    /// Base HTTP/HTTPS URL of the `gesang` hub.
    pub hub_url: String,
    /// Registered node display name.
    pub name: String,
    /// Host operating system.
    pub os: NodeOs,
    /// Grouping tags reported by this node.
    #[serde(default)]
    pub tags: Vec<String>,
}

impl std::fmt::Debug for NodeCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeCredentials")
            .field("node_id", &self.node_id)
            .field("hub_url", &self.hub_url)
            .field("name", &self.name)
            .field("os", &self.os)
            .field("tags", &self.tags)
            .finish_non_exhaustive()
    }
}

/// Loopback hook endpoint metadata written on daemon startup with `0600` permissions on Unix.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookEndpoint {
    /// Bound `127.0.0.1` TCP port.
    pub port: u16,
    /// Random per-daemon 32-byte hex secret passed in `X-Gesang-Hook-Token`.
    #[serde(with = "zeroizing_serde")]
    pub token: Zeroizing<String>,
}

mod zeroizing_serde {
    use serde::{Deserialize, Deserializer, Serializer};
    use zeroize::Zeroizing;

    pub(super) fn serialize<S>(value: &Zeroizing<String>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(value.as_str())
    }

    pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<Zeroizing<String>, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer).map(Zeroizing::new)
    }
}

impl std::fmt::Debug for HookEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookEndpoint")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

/// Returns the default state directory (`$XDG_STATE_HOME/gesang-node` or `$HOME/.local/state/gesang-node`).
#[must_use]
pub fn default_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("gesang-node");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".local/state/gesang-node");
    }
    PathBuf::from(".gesang-node")
}

/// Writes `credentials` atomically to `<state_dir>/credentials.json` with `0600` mode on Unix.
pub fn save_credentials(state_dir: &Path, creds: &NodeCredentials) -> Result<PathBuf> {
    let path = state_dir.join("credentials.json");
    let bytes = serde_json::to_vec_pretty(creds)?;
    write_secret_file(state_dir, &path, &bytes)?;
    Ok(path)
}

/// Loads node credentials from `<state_dir>/credentials.json`.
pub fn load_credentials(state_dir: &Path) -> Result<NodeCredentials> {
    let path = state_dir.join("credentials.json");
    let bytes = fs::read(&path).map_err(|source| NodeError::Io {
        path: path.clone(),
        source,
    })?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Writes `endpoint` atomically to `<state_dir>/hook-endpoint.json` with `0600` mode on Unix.
pub fn save_hook_endpoint(state_dir: &Path, endpoint: &HookEndpoint) -> Result<PathBuf> {
    let path = state_dir.join("hook-endpoint.json");
    let bytes = serde_json::to_vec_pretty(endpoint)?;
    write_secret_file(state_dir, &path, &bytes)?;
    Ok(path)
}

/// Loads loopback hook endpoint metadata from `<state_dir>/hook-endpoint.json`.
pub fn load_hook_endpoint(state_dir: &Path) -> Result<HookEndpoint> {
    let path = state_dir.join("hook-endpoint.json");
    let bytes = fs::read(&path).map_err(|source| NodeError::Io {
        path: path.clone(),
        source,
    })?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Generates a random 32-byte lowercase hex token.
pub fn generate_hex_token() -> Result<Zeroizing<String>> {
    let mut raw = [0_u8; 32];
    getrandom::fill(&mut raw).map_err(|_| NodeError::Randomness)?;
    let mut out = String::with_capacity(64);
    for b in raw {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    Ok(Zeroizing::new(out))
}

/// Constant-time byte slice equality check.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0_u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn write_secret_file(dir: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    fs::create_dir_all(dir).map_err(|source| NodeError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|source| {
            NodeError::Io {
                path: dir.to_path_buf(),
                source,
            }
        })?;
    }
    let tmp = path.with_extension(format!("tmp-{}", Uuid::new_v4().simple()));
    #[cfg(unix)]
    {
        use std::{io::Write as _, os::unix::fs::OpenOptionsExt};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|source| NodeError::Io {
                path: tmp.clone(),
                source,
            })?;
        file.write_all(bytes).map_err(|source| NodeError::Io {
            path: tmp.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| NodeError::Io {
            path: tmp.clone(),
            source,
        })?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, bytes).map_err(|source| NodeError::Io {
            path: tmp.clone(),
            source,
        })?;
    }
    fs::rename(&tmp, path).map_err(|source| NodeError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}
