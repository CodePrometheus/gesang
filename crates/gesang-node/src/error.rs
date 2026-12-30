//! Error types for `gesang-node`.

use std::path::PathBuf;

use thiserror::Error;

/// Result alias for node connector operations.
pub type Result<T> = std::result::Result<T, NodeError>;

/// Errors produced by `gesang-node` enrollment, storage, adapters, and tunnel transport.
#[derive(Debug, Error)]
pub enum NodeError {
    /// Invalid CLI flag, URL, or configuration parameter.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    /// Target workspace path is outside the configured allowlist.
    #[error("workspace path is not allowed: {0}")]
    WorkspaceDenied(String),
    /// Hub rejected enrollment or revoked the node bearer token.
    #[error("hub rejected authorization (status {0})")]
    Unauthorized(u16),
    /// Filesystem I/O failure.
    #[error("I/O error at {}: {source}", path.display())]
    Io {
        /// Path associated with the failure.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// JSON serialization or deserialization failure.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// HTTP transport error while talking to the hub or local hook server.
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    /// External CLI adapter invocation failed.
    #[error("adapter command failed: {0}")]
    Adapter(String),
    /// WebSocket tunnel error.
    #[error("tunnel error: {0}")]
    Tunnel(String),
    /// Cryptographic randomness source failed.
    #[error("OS randomness unavailable")]
    Randomness,
}
