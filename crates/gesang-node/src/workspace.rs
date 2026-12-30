//! Strict workspace root allowlist validation to prevent path traversal on remote spawns.

use std::path::{Component, Path, PathBuf};

use crate::error::{NodeError, Result};

/// Allowlist of canonicalized directory roots where remote sessions may be spawned.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceAllowlist {
    roots: Vec<PathBuf>,
}

impl WorkspaceAllowlist {
    /// Builds an allowlist by canonicalizing every existing configured root directory.
    pub fn from_roots(raw_roots: &[PathBuf]) -> Result<Self> {
        let mut roots = Vec::with_capacity(raw_roots.len());
        for raw in raw_roots {
            let canonical = std::fs::canonicalize(raw).map_err(|source| NodeError::Io {
                path: raw.clone(),
                source,
            })?;
            if !canonical.is_dir() {
                return Err(NodeError::InvalidConfig(format!(
                    "workspace root is not a directory: {}",
                    raw.display()
                )));
            }
            if !roots.contains(&canonical) {
                roots.push(canonical);
            }
        }
        Ok(Self { roots })
    }

    /// Returns `true` when at least one workspace root is configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Resolves and validates `requested` against the configured allowlist.
    ///
    /// Rejects any `..` traversal components, non-existent directories, or canonical paths
    /// outside every configured root.
    pub fn resolve(&self, requested: &str) -> Result<PathBuf> {
        let trimmed = requested.trim();
        if trimmed.is_empty() {
            return Err(NodeError::WorkspaceDenied(
                "workspace must not be empty".into(),
            ));
        }
        if self.roots.is_empty() {
            return Err(NodeError::WorkspaceDenied(
                "no --workspace-root allowlist configured".into(),
            ));
        }
        let req_path = Path::new(trimmed);
        if req_path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(NodeError::WorkspaceDenied(format!(
                "path traversal is forbidden: {trimmed}"
            )));
        }

        let candidate = if req_path.is_absolute() {
            std::fs::canonicalize(req_path)
                .map_err(|_| NodeError::WorkspaceDenied(format!("not found: {trimmed}")))?
        } else {
            let mut found = None;
            for root in &self.roots {
                let joined = root.join(req_path);
                if let Ok(canon) = std::fs::canonicalize(&joined) {
                    found = Some(canon);
                    break;
                }
            }
            found.ok_or_else(|| NodeError::WorkspaceDenied(format!("not found: {trimmed}")))?
        };

        if !candidate.is_dir() {
            return Err(NodeError::WorkspaceDenied(format!(
                "workspace is not a directory: {trimmed}"
            )));
        }
        if self.roots.iter().any(|root| candidate.starts_with(root)) {
            Ok(candidate)
        } else {
            Err(NodeError::WorkspaceDenied(format!(
                "workspace outside allowlist: {trimmed}"
            )))
        }
    }
}
