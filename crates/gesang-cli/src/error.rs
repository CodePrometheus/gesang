//! Error types for the `gesang` CLI and server.

use std::path::PathBuf;

/// Errors returned by `gesang` CLI and server operations.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// Invalid CLI arguments or configuration values.
    #[error("{0}")]
    InvalidArgument(String),

    /// Configuration file or profile was not found.
    #[error("configuration not found at {0}")]
    ConfigNotFound(PathBuf),

    /// Target file already exists and `--force` was not provided.
    #[error("file already exists at {0} (pass --force to overwrite)")]
    AlreadyExists(PathBuf),

    /// Required profile was not found or no default profile is configured.
    #[error("{0}")]
    ProfileNotFound(String),

    /// Failed to read or write a local file.
    #[error("I/O error at {path}: {source}")]
    Io {
        /// File or directory path.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },

    /// Failed to parse or serialize TOML configuration.
    #[error("TOML configuration error: {0}")]
    Toml(String),

    /// Failed to parse or serialize JSON payloads.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Client transport or remote API error.
    #[error("{0}")]
    Client(#[from] gesang_client::ClientError),

    /// Core kernel or storage error.
    #[error("{0}")]
    Core(#[from] gesang_core::Error),

    /// Host HTTP/SSE gateway error.
    #[error("{0}")]
    Host(#[from] gesang_host::HostBuildError),

    /// HTTP client request failed.
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),

    /// Server runtime or diagnostic check failed.
    #[error("{0}")]
    Runtime(String),
}
