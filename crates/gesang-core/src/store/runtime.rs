//! SQLite persistence for server-driven runtime configs (`node_policy`, `mcp_overrides`, `ui_bootstrap`).

use gesang_api::{
    McpCatalogOverrides, NodeRuntimePolicy, UiBootstrapConfig, validate_ui_bootstrap_config,
};
use jiff::Timestamp;
use sha2::{Digest as _, Sha256};

use crate::{Error, Result, Store, store::database::query};

const KEY_NODE_POLICY: &str = "node_policy";
const KEY_MCP_OVERRIDES: &str = "mcp_overrides";
const KEY_UI_BOOTSTRAP: &str = "ui_bootstrap";

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

impl Store {
    async fn load_runtime_config(&self, key: &str) -> Result<Option<(i64, String)>> {
        let row = query(
            self.database.executor(),
            "SELECT revision, payload_json FROM runtime_configs WHERE config_key = $1",
        )
        .bind(key)
        .fetch_optional()
        .await?;
        match row {
            Some(r) => Ok(Some((r.try_get("revision")?, r.try_get("payload_json")?))),
            None => Ok(None),
        }
    }

    async fn save_runtime_config(&self, key: &str, payload_json: &str) -> Result<(i64, String)> {
        let prev = self.load_runtime_config(key).await?;
        let revision = prev.map_or(1, |(r, _)| r + 1);
        let sha256 = sha256_hex(payload_json.as_bytes());
        let updated_at = Timestamp::now().to_string();
        query(
            self.database.executor(),
            "INSERT INTO runtime_configs (config_key, revision, payload_json, sha256, updated_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT(config_key) DO UPDATE SET \
                revision = excluded.revision, \
                payload_json = excluded.payload_json, \
                sha256 = excluded.sha256, \
                updated_at = excluded.updated_at",
        )
        .bind(key)
        .bind(revision)
        .bind(payload_json)
        .bind(&sha256)
        .bind(&updated_at)
        .execute()
        .await?;
        Ok((revision, sha256))
    }

    /// Loads the persisted [`NodeRuntimePolicy`] only if an owner has explicitly saved one.
    pub async fn get_node_runtime_policy_if_set(&self) -> Result<Option<NodeRuntimePolicy>> {
        let Some((rev, json_str)) = self.load_runtime_config(KEY_NODE_POLICY).await? else {
            return Ok(None);
        };
        let mut policy: NodeRuntimePolicy =
            serde_json::from_str(&json_str).map_err(|_| Error::InvalidMetadata)?;
        policy.revision = rev;
        policy.sha256 = sha256_hex(json_str.as_bytes());
        Ok(Some(policy.clamped()))
    }

    /// Loads the persisted [`NodeRuntimePolicy`] or compiled defaults when unset.
    pub async fn get_node_runtime_policy(&self) -> Result<NodeRuntimePolicy> {
        let Some((rev, json_str)) = self.load_runtime_config(KEY_NODE_POLICY).await? else {
            let mut default = NodeRuntimePolicy::default().clamped();
            let raw = serde_json::to_string(&default).map_err(|_| Error::InvalidMetadata)?;
            default.sha256 = sha256_hex(raw.as_bytes());
            return Ok(default);
        };
        let mut policy: NodeRuntimePolicy =
            serde_json::from_str(&json_str).map_err(|_| Error::InvalidMetadata)?;
        policy.revision = rev;
        policy.sha256 = sha256_hex(json_str.as_bytes());
        Ok(policy.clamped())
    }

    /// Saves a clamped [`NodeRuntimePolicy`] with auto-incremented revision and SHA-256.
    pub async fn put_node_runtime_policy(
        &self,
        policy: NodeRuntimePolicy,
    ) -> Result<NodeRuntimePolicy> {
        let mut cleaned = policy.clamped();
        cleaned.sha256 = String::new();
        let json_str = serde_json::to_string(&cleaned).map_err(|_| Error::InvalidMetadata)?;
        let (revision, sha256) = self.save_runtime_config(KEY_NODE_POLICY, &json_str).await?;
        cleaned.revision = revision;
        cleaned.sha256 = sha256;
        Ok(cleaned)
    }

    /// Loads persisted [`McpCatalogOverrides`] or defaults when unset.
    pub async fn get_mcp_catalog_overrides(&self) -> Result<McpCatalogOverrides> {
        let Some((rev, json_str)) = self.load_runtime_config(KEY_MCP_OVERRIDES).await? else {
            return Ok(McpCatalogOverrides::default());
        };
        let mut overrides: McpCatalogOverrides =
            serde_json::from_str(&json_str).map_err(|_| Error::InvalidMetadata)?;
        overrides.revision = rev;
        Ok(overrides)
    }

    /// Saves [`McpCatalogOverrides`] with auto-incremented revision.
    pub async fn put_mcp_catalog_overrides(
        &self,
        mut overrides: McpCatalogOverrides,
    ) -> Result<McpCatalogOverrides> {
        overrides.disabled_tools.truncate(64);
        overrides.dynamic_tools.truncate(32);
        let json_str = serde_json::to_string(&overrides).map_err(|_| Error::InvalidMetadata)?;
        let (revision, _) = self
            .save_runtime_config(KEY_MCP_OVERRIDES, &json_str)
            .await?;
        overrides.revision = revision;
        Ok(overrides)
    }

    /// Loads persisted [`UiBootstrapConfig`] or defaults when unset.
    pub async fn get_ui_bootstrap_config(&self) -> Result<UiBootstrapConfig> {
        let Some((rev, json_str)) = self.load_runtime_config(KEY_UI_BOOTSTRAP).await? else {
            return Ok(UiBootstrapConfig::default());
        };
        let mut cfg: UiBootstrapConfig =
            serde_json::from_str(&json_str).map_err(|_| Error::InvalidMetadata)?;
        cfg.revision = rev;
        Ok(cfg)
    }

    /// Validates and saves [`UiBootstrapConfig`] with auto-incremented revision.
    pub async fn put_ui_bootstrap_config(
        &self,
        mut cfg: UiBootstrapConfig,
    ) -> Result<UiBootstrapConfig> {
        validate_ui_bootstrap_config(&cfg).map_err(Error::InvalidCommand)?;
        let json_str = serde_json::to_string(&cfg).map_err(|_| Error::InvalidMetadata)?;
        let (revision, _) = self
            .save_runtime_config(KEY_UI_BOOTSTRAP, &json_str)
            .await?;
        cfg.revision = revision;
        Ok(cfg)
    }
}
