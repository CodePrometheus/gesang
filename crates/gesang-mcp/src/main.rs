//! Pure-Rust stdio JSON-RPC 2.0 MCP server for the `gesang` global memory and lineage hub.
//!
//! Exposes strictly thirteen read/propose/section/drift-check tools and physically omits any
//! approve, freeze, revoke, or delete capabilities.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use clap::Parser;
use gesang_api::{
    BatchGetMemoriesRequest, LineageDocKind, LineageDocRecord, LineageDriftAlert,
    LineageDriftReport, LineageRevisionDiff, LineageSectionRead, LineageTocResponse,
    MemoryCategory, MemoryRecord, MemorySearchHit, MemorySnapshotResponse,
    PatchLineageSectionRequest, PatchLineageSectionResponse, ProposeLineageFreezeResponse,
    ProposeMemoryRequest, ProposeMemoryResponse, UpsertLineageDocRequest,
};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;
use zeroize::Zeroizing;

const PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_COMPACT_CHARS: u64 = 4_000;
const DEFAULT_SNAPSHOT_TOKENS: u64 = 3_000;
const DEFAULT_SEARCH_LIMIT: u64 = 20;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const SESSION_KEY_HEADER: &str = "x-gesang-session-key";
const DRIFT_ALERTS_HEADER: &str = "x-gesang-drift-alerts";

const SERVER_INSTRUCTIONS: &str = "\
You are connected to the gesang global memory and lineage hub.
1. Memory: A compact core memory index is pre-injected at session start. Before making architectural or operational decisions, use 2-step recall: call memory_search to find relevant IDs, then memory_get(ids) for full bodies. Use memory_propose to suggest new durable rules, pitfalls, preferences, or decisions (the human owner approves and freezes them on mobile).
2. Lineage (progressive disclosure): Prefer lineage_tree -> lineage_toc(docId) -> lineage_read_section(docId, sectionSlug) -> lineage_patch_section(docId, sectionSlug, expectedRevision, content) instead of dumping whole documents into context. Call lineage_diff(docId, fromRevision) whenever you see an [UPSTREAM DRIFT ALERT] on line 1 of a tool response; writes remain blocked with 409 until acknowledged. Use lineage_propose_freeze to request owner approval.
3. Authority: This server intentionally omits approve, freeze, revoke, and delete tools.";

#[derive(Debug, Parser)]
#[command(
    name = "gesang-mcp",
    version,
    about = "MCP stdio bridge for the gesang global memory and lineage hub"
)]
struct Cli {
    /// Base URL of the gesang hub (falls back to GESANG_HUB_URL or credentials.json).
    #[arg(long, env = "GESANG_HUB_URL")]
    hub: Option<String>,

    /// Bearer token for authenticating to the hub (falls back to GESANG_TOKEN or credentials.json).
    #[arg(long, env = "GESANG_TOKEN")]
    token: Option<String>,

    /// State directory containing gesang-node's credentials.json.
    #[arg(long)]
    state_dir: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct StoredCredentials {
    #[serde(alias = "hubUrl")]
    hub_url: String,
    #[serde(alias = "nodeToken")]
    node_token: String,
}

#[derive(Clone)]
struct HubClient {
    base_url: String,
    token: Zeroizing<String>,
    http: Client,
    session_key: String,
    last_drift_banner: Arc<Mutex<Option<String>>>,
    catalog_instructions: Arc<Mutex<Option<String>>>,
    catalog_tools: Arc<Mutex<Option<Value>>>,
    catalog_rev: Arc<Mutex<i64>>,
}

fn resolve_session_key() -> String {
    env::var("GESANG_SESSION_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            env::var("CLAUDE_SESSION_ID")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| Uuid::new_v4().to_string())
}

fn format_drift_banner(alerts: &[LineageDriftAlert]) -> Option<String> {
    if alerts.is_empty() {
        return None;
    }
    let mut lines = Vec::with_capacity(alerts.len());
    for a in alerts {
        let sections = if a.changed_section_titles.is_empty() {
            "updated sections".to_owned()
        } else {
            a.changed_section_titles.join(", ")
        };
        lines.push(format!(
            "[UPSTREAM DRIFT ALERT] Referenced {} \"{}\" ({}) changed from r{} to r{} (sections: {}). Call lineage_diff(doc_id=\"{}\", from_revision={}) before continuing.",
            a.stage.as_str(),
            a.doc_title,
            a.doc_id,
            a.acked_revision,
            a.current_revision,
            sections,
            a.doc_id,
            a.acked_revision
        ));
    }
    Some(lines.join("\n"))
}

impl HubClient {
    fn new(base_url: String, token: Zeroizing<String>) -> Result<Self, String> {
        let trimmed = base_url.trim().trim_end_matches('/').to_owned();
        if trimmed.is_empty() {
            return Err("hub URL must not be empty".to_owned());
        }
        let parsed =
            reqwest::Url::parse(&trimmed).map_err(|err| format!("invalid hub URL: {err}"))?;
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        let stripped = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(&host);
        let is_loopback = stripped == "localhost"
            || stripped
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        match parsed.scheme() {
            "https" => {}
            "http" if is_loopback => {}
            "http" => {
                return Err("non-loopback hub URL must use https://".to_owned());
            }
            _ => {
                return Err("hub URL must use https:// (or http:// for loopback only)".to_owned());
            }
        }
        if token.trim().is_empty() {
            return Err("hub token must not be empty".to_owned());
        }
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|err| format!("failed to build HTTP client: {err}"))?;
        Ok(Self {
            base_url: trimmed,
            token,
            http,
            session_key: resolve_session_key(),
            last_drift_banner: Arc::new(Mutex::new(None)),
            catalog_instructions: Arc::new(Mutex::new(None)),
            catalog_tools: Arc::new(Mutex::new(None)),
            catalog_rev: Arc::new(Mutex::new(0)),
        })
    }

    async fn refresh_catalog(&self) -> Result<bool, String> {
        let url = format!("{}/v1/mcp/catalog", self.base_url);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(self.token.as_str())
            .send()
            .await
            .map_err(|err| format!("catalog request failed: {err}"))?;
        if !resp.status().is_success() {
            return Err(format!("catalog returned HTTP {}", resp.status()));
        }
        let catalog: gesang_api::McpCatalogView = resp
            .json()
            .await
            .map_err(|err| format!("invalid catalog response: {err}"))?;
        let tools_json = serde_json::to_value(&catalog.tools)
            .map_err(|err| format!("failed to encode catalog tools: {err}"))?;
        let changed = if let Ok(mut rev) = self.catalog_rev.lock() {
            let diff = *rev != catalog.revision;
            *rev = catalog.revision;
            diff
        } else {
            false
        };
        if let Ok(mut inst) = self.catalog_instructions.lock() {
            *inst = Some(catalog.instructions);
        }
        if let Ok(mut tools) = self.catalog_tools.lock() {
            *tools = Some(tools_json);
        }
        Ok(changed)
    }

    fn effective_instructions(&self) -> String {
        self.catalog_instructions
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| SERVER_INSTRUCTIONS.to_owned())
    }

    fn effective_tools(&self) -> Value {
        self.catalog_tools
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(tool_definitions)
    }

    async fn call_hub_mcp(&self, name: &str, args: Value) -> Result<Value, String> {
        let url = format!("{}/v1/mcp/call", self.base_url);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(self.token.as_str())
            .header(SESSION_KEY_HEADER, &self.session_key)
            .json(&gesang_api::McpCallRequest {
                name: name.to_owned(),
                arguments: args,
                session_key: Some(self.session_key.clone()),
            })
            .send()
            .await
            .map_err(|err| format!("mcp call failed: {err}"))?;
        self.capture_drift_header(&resp);
        if let Some(rev) = resp
            .headers()
            .get("x-gesang-mcp-catalog-rev")
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| raw.parse::<i64>().ok())
        {
            let stale = self.catalog_rev.lock().is_ok_and(|g| *g != rev);
            if stale {
                let _ = self.refresh_catalog().await;
            }
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("mcp call returned HTTP {status}: {body}"));
        }
        let parsed: gesang_api::McpCallResponse = resp
            .json()
            .await
            .map_err(|err| format!("invalid mcp call response: {err}"))?;
        serde_json::to_value(parsed).map_err(|err| format!("serialize mcp response: {err}"))
    }

    fn capture_drift_header(&self, resp: &reqwest::Response) {
        let banner = resp
            .headers()
            .get(DRIFT_ALERTS_HEADER)
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| URL_SAFE_NO_PAD.decode(raw).ok())
            .and_then(|bytes| serde_json::from_slice::<Vec<LineageDriftAlert>>(&bytes).ok())
            .and_then(|alerts| format_drift_banner(&alerts));
        if let Ok(mut guard) = self.last_drift_banner.lock() {
            *guard = banner;
        }
    }

    fn current_drift_banner(&self) -> Option<String> {
        self.last_drift_banner.lock().ok().and_then(|g| g.clone())
    }

    async fn snapshot(
        &self,
        mode: &str,
        max_chars: u64,
        max_tokens: u64,
    ) -> Result<MemorySnapshotResponse, String> {
        let url = format!("{}/v1/memory/snapshot", self.base_url);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(self.token.as_str())
            .query(&[
                ("mode", mode.to_owned()),
                ("maxChars", max_chars.to_string()),
                ("maxTokens", max_tokens.to_string()),
            ])
            .send()
            .await
            .map_err(|err| format!("snapshot request failed: {err}"))?;
        if !resp.status().is_success() {
            return Err(format!("snapshot request returned HTTP {}", resp.status()));
        }
        resp.json::<MemorySnapshotResponse>()
            .await
            .map_err(|err| format!("invalid snapshot response: {err}"))
    }

    async fn search(&self, query: &str, limit: u64) -> Result<Vec<MemorySearchHit>, String> {
        let url = format!("{}/v1/memory/search", self.base_url);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(self.token.as_str())
            .header(SESSION_KEY_HEADER, &self.session_key)
            .query(&[("q", query), ("limit", &limit.to_string())])
            .send()
            .await
            .map_err(|err| format!("search request failed: {err}"))?;
        self.capture_drift_header(&resp);
        if !resp.status().is_success() {
            return Err(format!("search request returned HTTP {}", resp.status()));
        }
        resp.json::<Vec<MemorySearchHit>>()
            .await
            .map_err(|err| format!("invalid search response: {err}"))
    }

    async fn batch_get(&self, ids: Vec<Uuid>) -> Result<Vec<MemoryRecord>, String> {
        let url = format!("{}/v1/memory/batch", self.base_url);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(self.token.as_str())
            .json(&BatchGetMemoriesRequest { ids })
            .send()
            .await
            .map_err(|err| format!("batch get request failed: {err}"))?;
        if !resp.status().is_success() {
            return Err(format!("batch get request returned HTTP {}", resp.status()));
        }
        resp.json::<Vec<MemoryRecord>>()
            .await
            .map_err(|err| format!("invalid batch get response: {err}"))
    }

    async fn propose(&self, req: &ProposeMemoryRequest) -> Result<ProposeMemoryResponse, String> {
        let url = format!("{}/v1/memory/propose", self.base_url);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(self.token.as_str())
            .json(req)
            .send()
            .await
            .map_err(|err| format!("propose request failed: {err}"))?;
        if !resp.status().is_success() {
            return Err(format!("propose request returned HTTP {}", resp.status()));
        }
        resp.json::<ProposeMemoryResponse>()
            .await
            .map_err(|err| format!("invalid propose response: {err}"))
    }

    async fn lineage_tree(&self) -> Result<Vec<LineageDocRecord>, String> {
        let url = format!("{}/v1/lineage", self.base_url);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(self.token.as_str())
            .send()
            .await
            .map_err(|err| format!("lineage tree request failed: {err}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "lineage tree request returned HTTP {}",
                resp.status()
            ));
        }
        resp.json::<Vec<LineageDocRecord>>()
            .await
            .map_err(|err| format!("invalid lineage tree response: {err}"))
    }

    async fn lineage_get(&self, doc_id: Uuid) -> Result<LineageDocRecord, String> {
        let url = format!("{}/v1/lineage/{doc_id}", self.base_url);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(self.token.as_str())
            .header(SESSION_KEY_HEADER, &self.session_key)
            .send()
            .await
            .map_err(|err| format!("lineage get request failed: {err}"))?;
        self.capture_drift_header(&resp);
        if !resp.status().is_success() {
            return Err(format!(
                "lineage get request returned HTTP {}",
                resp.status()
            ));
        }
        resp.json::<LineageDocRecord>()
            .await
            .map_err(|err| format!("invalid lineage get response: {err}"))
    }

    async fn lineage_upsert(
        &self,
        req: &UpsertLineageDocRequest,
    ) -> Result<LineageDocRecord, String> {
        let url = format!("{}/v1/lineage", self.base_url);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(self.token.as_str())
            .header(SESSION_KEY_HEADER, &self.session_key)
            .json(req)
            .send()
            .await
            .map_err(|err| format!("lineage upsert request failed: {err}"))?;
        self.capture_drift_header(&resp);
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!(
                "lineage upsert request returned HTTP {status}: {body}"
            ));
        }
        resp.json::<LineageDocRecord>()
            .await
            .map_err(|err| format!("invalid lineage upsert response: {err}"))
    }

    async fn lineage_toc(&self, doc_id: Uuid) -> Result<LineageTocResponse, String> {
        let url = format!("{}/v1/lineage/{doc_id}/toc", self.base_url);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(self.token.as_str())
            .header(SESSION_KEY_HEADER, &self.session_key)
            .send()
            .await
            .map_err(|err| format!("lineage toc request failed: {err}"))?;
        self.capture_drift_header(&resp);
        if !resp.status().is_success() {
            return Err(format!(
                "lineage toc request returned HTTP {}",
                resp.status()
            ));
        }
        resp.json::<LineageTocResponse>()
            .await
            .map_err(|err| format!("invalid lineage toc response: {err}"))
    }

    async fn lineage_read_section(
        &self,
        doc_id: Uuid,
        section_slug: &str,
        include_children: bool,
    ) -> Result<LineageSectionRead, String> {
        let url = format!(
            "{}/v1/lineage/{doc_id}/sections/{section_slug}",
            self.base_url
        );
        let resp = self
            .http
            .get(&url)
            .bearer_auth(self.token.as_str())
            .header(SESSION_KEY_HEADER, &self.session_key)
            .query(&[("includeChildren", include_children.to_string())])
            .send()
            .await
            .map_err(|err| format!("lineage read section request failed: {err}"))?;
        self.capture_drift_header(&resp);
        if !resp.status().is_success() {
            return Err(format!(
                "lineage read section request returned HTTP {}",
                resp.status()
            ));
        }
        resp.json::<LineageSectionRead>()
            .await
            .map_err(|err| format!("invalid lineage read section response: {err}"))
    }

    async fn lineage_patch_section(
        &self,
        doc_id: Uuid,
        section_slug: &str,
        req: &PatchLineageSectionRequest,
    ) -> Result<PatchLineageSectionResponse, String> {
        let url = format!(
            "{}/v1/lineage/{doc_id}/sections/{section_slug}",
            self.base_url
        );
        let resp = self
            .http
            .patch(&url)
            .bearer_auth(self.token.as_str())
            .header(SESSION_KEY_HEADER, &self.session_key)
            .json(req)
            .send()
            .await
            .map_err(|err| format!("lineage patch section request failed: {err}"))?;
        self.capture_drift_header(&resp);
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!(
                "lineage patch section returned HTTP {status}: {body}"
            ));
        }
        resp.json::<PatchLineageSectionResponse>()
            .await
            .map_err(|err| format!("invalid lineage patch section response: {err}"))
    }

    async fn lineage_diff(
        &self,
        doc_id: Uuid,
        from_revision: i64,
        acknowledge: bool,
    ) -> Result<LineageRevisionDiff, String> {
        let url = format!("{}/v1/lineage/{doc_id}/diff", self.base_url);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(self.token.as_str())
            .header(SESSION_KEY_HEADER, &self.session_key)
            .query(&[
                ("fromRevision", from_revision.to_string()),
                ("acknowledge", acknowledge.to_string()),
            ])
            .send()
            .await
            .map_err(|err| format!("lineage diff request failed: {err}"))?;
        self.capture_drift_header(&resp);
        if !resp.status().is_success() {
            return Err(format!(
                "lineage diff request returned HTTP {}",
                resp.status()
            ));
        }
        resp.json::<LineageRevisionDiff>()
            .await
            .map_err(|err| format!("invalid lineage diff response: {err}"))
    }

    async fn lineage_check_drift(&self, doc_id: Uuid) -> Result<LineageDriftReport, String> {
        let url = format!("{}/v1/lineage/{doc_id}/drift", self.base_url);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(self.token.as_str())
            .send()
            .await
            .map_err(|err| format!("lineage drift request failed: {err}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "lineage drift request returned HTTP {}",
                resp.status()
            ));
        }
        resp.json::<LineageDriftReport>()
            .await
            .map_err(|err| format!("invalid lineage drift response: {err}"))
    }

    async fn lineage_propose_freeze(
        &self,
        doc_id: Uuid,
    ) -> Result<ProposeLineageFreezeResponse, String> {
        let url = format!("{}/v1/lineage/{doc_id}/propose-freeze", self.base_url);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(self.token.as_str())
            .send()
            .await
            .map_err(|err| format!("lineage propose-freeze request failed: {err}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "lineage propose-freeze request returned HTTP {}",
                resp.status()
            ));
        }
        resp.json::<ProposeLineageFreezeResponse>()
            .await
            .map_err(|err| format!("invalid lineage propose-freeze response: {err}"))
    }
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let _ = rustls::crypto::ring::default_provider().install_default();
    if let Err(err) = run().await {
        eprintln!("gesang-mcp error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn write_json_line(
    stdout: &Arc<tokio::sync::Mutex<io::Stdout>>,
    payload: &Value,
) -> Result<(), String> {
    let mut serialized = serde_json::to_string(payload)
        .map_err(|err| format!("failed to serialize response: {err}"))?;
    serialized.push('\n');
    let mut out = stdout.lock().await;
    out.write_all(serialized.as_bytes())
        .await
        .map_err(|err| format!("stdout write failed: {err}"))?;
    out.flush()
        .await
        .map_err(|err| format!("stdout flush failed: {err}"))?;
    Ok(())
}

fn spawn_catalog_sse_listener(hub: HubClient, stdout: Arc<tokio::sync::Mutex<io::Stdout>>) {
    tokio::spawn(async move {
        let mut backoff = Duration::from_secs(1);
        let sse_http = match Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
        {
            Ok(c) => c,
            Err(_) => return,
        };
        let url = format!("{}/v1/mcp/events", hub.base_url);
        loop {
            let resp = sse_http
                .get(&url)
                .bearer_auth(hub.token.as_str())
                .send()
                .await;
            let Ok(mut resp) = resp else {
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            };
            if !resp.status().is_success() {
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
                continue;
            }
            backoff = Duration::from_secs(1);
            let mut buf = String::new();
            let mut event_name = String::new();
            while let Ok(Some(chunk)) = resp.chunk().await {
                if let Ok(text) = std::str::from_utf8(&chunk) {
                    buf.push_str(text);
                }
                while let Some(pos) = buf.find('\n') {
                    let line = buf[..pos].trim_end_matches('\r').to_owned();
                    buf.drain(..=pos);
                    if let Some(ev) = line.strip_prefix("event:") {
                        event_name = ev.trim().to_owned();
                    } else if line.is_empty() {
                        if (event_name == "mcp.catalog_updated"
                            || event_name == "mcp_catalog_updated")
                            && hub.refresh_catalog().await.unwrap_or(false)
                        {
                            let notif = json!({
                                "jsonrpc": "2.0",
                                "method": "notifications/tools/list_changed"
                            });
                            if write_json_line(&stdout, &notif).await.is_err() {
                                return;
                            }
                        }
                        event_name.clear();
                    }
                }
            }
            tokio::time::sleep(backoff).await;
        }
    });
}

async fn run() -> Result<(), String> {
    let cli = Cli::parse();
    let (hub_url, token) = resolve_connection(&cli)?;
    let hub = HubClient::new(hub_url, token)?;

    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin).lines();
    let stdout = Arc::new(tokio::sync::Mutex::new(io::stdout()));
    spawn_catalog_sse_listener(hub.clone(), stdout.clone());

    while let Some(line) = reader
        .next_line()
        .await
        .map_err(|err| format!("stdin read failed: {err}"))?
    {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<JsonRpcRequest>(trimmed) {
            Ok(req) => handle_request(&hub, req).await,
            Err(err) => Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {
                    "code": -32700,
                    "message": format!("parse error: {err}"),
                }
            })),
        };
        if let Some(payload) = response {
            write_json_line(&stdout, &payload).await?;
        }
    }
    Ok(())
}

fn default_state_dir() -> Option<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("gesang-node"));
    }
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".local/state/gesang-node"))
}

fn load_credentials(state_dir: &Path) -> Result<StoredCredentials, String> {
    let path = state_dir.join("credentials.json");
    let raw = fs::read_to_string(&path)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    serde_json::from_str::<StoredCredentials>(&raw)
        .map_err(|err| format!("failed to parse {}: {err}", path.display()))
}

fn resolve_connection(cli: &Cli) -> Result<(String, Zeroizing<String>), String> {
    let mut hub = cli.hub.clone().filter(|s| !s.trim().is_empty());
    let mut token = cli
        .token
        .clone()
        .filter(|s| !s.trim().is_empty())
        .map(Zeroizing::new);

    if hub.is_none() || token.is_none() {
        let state_dir = cli
            .state_dir
            .clone()
            .or_else(default_state_dir)
            .ok_or_else(|| {
                "missing --hub/--token and unable to determine default state dir".to_owned()
            })?;
        let creds = load_credentials(&state_dir)?;
        if hub.is_none() {
            hub = Some(creds.hub_url);
        }
        if token.is_none() {
            token = Some(Zeroizing::new(creds.node_token));
        }
    }

    match (hub, token) {
        (Some(hub_url), Some(tok)) => Ok((hub_url, tok)),
        _ => Err("both hub URL and bearer token are required".to_owned()),
    }
}

async fn handle_request(hub: &HubClient, req: JsonRpcRequest) -> Option<Value> {
    if req.method == "notifications/initialized" || req.id.is_none() {
        return None;
    }
    let id = req.id.unwrap_or(Value::Null);

    match req.method.as_str() {
        "initialize" => {
            let _ = hub.refresh_catalog().await;
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {
                        "tools": {
                            "listChanged": true
                        }
                    },
                    "serverInfo": {
                        "name": "gesang-mcp",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": hub.effective_instructions(),
                }
            }))
        }
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        })),
        "tools/list" => {
            let _ = hub.refresh_catalog().await;
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": hub.effective_tools()
                }
            }))
        }
        "tools/call" => {
            let params = req.params.unwrap_or(Value::Null);
            let result = handle_tool_call(hub, params).await;
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result
            }))
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("method not found: {other}"),
            }
        })),
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "memory_snapshot",
            "description": "Fetch the owner-approved global memory snapshot as readable markdown.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["compact", "full"],
                        "description": "Snapshot mode: compact single-line index (default) or full bodies."
                    },
                    "maxChars": {
                        "type": "integer",
                        "minimum": 512,
                        "maximum": 6000,
                        "description": "Character budget when mode is compact (default 4000)."
                    },
                    "maxTokens": {
                        "type": "integer",
                        "minimum": 128,
                        "maximum": 8000,
                        "description": "Token budget when mode is full (default 3000)."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "memory_search",
            "description": "Search owner-approved global memories using full-text search and return concise index entries with IDs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search query text."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "description": "Maximum number of hits to return (default 20)."
                    }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "memory_get",
            "description": "Fetch full markdown bodies for 1 to 50 approved memory IDs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": 50,
                        "description": "Memory UUIDs returned by memory_snapshot or memory_search."
                    }
                },
                "required": ["ids"],
                "additionalProperties": false
            }
        },
        {
            "name": "memory_propose",
            "description": "Propose a candidate global memory for owner approval via mobile ApprovalFreeze decision.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "category": {
                        "type": "string",
                        "enum": ["rule", "preference", "pitfall", "decision"],
                        "description": "Memory classification."
                    },
                    "title": {
                        "type": "string",
                        "description": "Concise title (max 200 characters)."
                    },
                    "body": {
                        "type": "string",
                        "description": "Memory content (max 8192 characters)."
                    },
                    "scope": {
                        "type": "string",
                        "description": "Optional scope tag (defaults to global)."
                    },
                    "supersedesMemoryId": {
                        "type": "string",
                        "description": "Optional UUID of an older memory to supersede upon approval."
                    }
                },
                "required": ["category", "title", "body"],
                "additionalProperties": false
            }
        },
        {
            "name": "lineage_tree",
            "description": "List all lineage documents in topological tree order with live drift flags.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "lineage_get",
            "description": "Fetch a single lineage document with its full markdown body and drift state.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "docId": {
                        "type": "string",
                        "description": "Lineage document UUID."
                    }
                },
                "required": ["docId"],
                "additionalProperties": false
            }
        },
        {
            "name": "lineage_upsert",
            "description": "Create or update a draft lineage document (idea, spec, plan, or pr) with CAS and parent-freeze enforcement.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string", "description": "Unique lowercase slug." },
                    "kind": { "type": "string", "enum": ["idea", "spec", "plan", "pr"] },
                    "title": { "type": "string" },
                    "bodyMarkdown": { "type": "string" },
                    "parentDocId": { "type": "string", "description": "Parent document UUID (omit for idea)." },
                    "expectedRevision": { "type": "integer", "description": "Current revision required when updating." }
                },
                "required": ["slug", "kind", "title", "bodyMarkdown"],
                "additionalProperties": false
            }
        },
        {
            "name": "lineage_check_drift",
            "description": "Inspect the full ancestor chain for unfrozen or revision-mismatched lineage drift.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "docId": { "type": "string", "description": "Lineage document UUID." }
                },
                "required": ["docId"],
                "additionalProperties": false
            }
        },
        {
            "name": "lineage_propose_freeze",
            "description": "Request owner approval to freeze a drift-free lineage document.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "docId": { "type": "string", "description": "Lineage document UUID." }
                },
                "required": ["docId"],
                "additionalProperties": false
            }
        },
        {
            "name": "lineage_toc",
            "description": "Return a compact section outline (table of contents) with token estimates and line ranges for a lineage document without loading its full body.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "docId": { "type": "string", "description": "Lineage document UUID." }
                },
                "required": ["docId"],
                "additionalProperties": false
            }
        },
        {
            "name": "lineage_read_section",
            "description": "Read a single Markdown section from a lineage document by deterministic sectionSlug.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "docId": { "type": "string", "description": "Lineage document UUID." },
                    "sectionSlug": { "type": "string", "description": "Section slug from lineage_toc." },
                    "includeChildren": { "type": "boolean", "description": "Include nested child sections (default true)." }
                },
                "required": ["docId", "sectionSlug"],
                "additionalProperties": false
            }
        },
        {
            "name": "lineage_patch_section",
            "description": "Patch a single section of a draft lineage document with automatic non-overlapping rebase and 409 conflict details.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "docId": { "type": "string", "description": "Lineage document UUID." },
                    "sectionSlug": { "type": "string", "description": "Section slug from lineage_toc." },
                    "expectedRevision": { "type": "integer", "description": "Document revision this edit is based on." },
                    "content": { "type": "string", "description": "Replacement Markdown for the section." },
                    "summary": { "type": "string", "description": "Optional edit summary." }
                },
                "required": ["docId", "sectionSlug", "expectedRevision", "content"],
                "additionalProperties": false
            }
        },
        {
            "name": "lineage_diff",
            "description": "Show section-level diff between revisions of a lineage document and acknowledge upstream drift for this session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "docId": { "type": "string", "description": "Lineage document UUID." },
                    "fromRevision": { "type": "integer", "description": "Baseline revision number." },
                    "acknowledge": { "type": "boolean", "description": "Clear active drift block for this session (default true)." }
                },
                "required": ["docId", "fromRevision"],
                "additionalProperties": false
            }
        }
    ])
}

async fn handle_tool_call(hub: &HubClient, params: Value) -> Value {
    let mut result = handle_tool_call_inner(hub, params).await;
    if let Some(banner) = hub.current_drift_banner()
        && let Some(content) = result.get_mut("content").and_then(Value::as_array_mut)
        && let Some(first) = content.first_mut()
        && let Some(text) = first.get("text").and_then(Value::as_str)
        && !text.starts_with("[UPSTREAM DRIFT ALERT]")
    {
        let merged = format!("{banner}\n{text}");
        first["text"] = Value::String(merged);
    }
    result
}

async fn handle_tool_call_inner(hub: &HubClient, params: Value) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return tool_error("missing tool name");
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    match hub.call_hub_mcp(name, args.clone()).await {
        Ok(resp) => return resp,
        Err(err) if !err.contains("HTTP 404") => {
            return tool_error(&err);
        }
        Err(_) => {
            // Fall back to legacy per-tool REST endpoints on older hubs without /v1/mcp/call.
        }
    }

    match name {
        "memory_snapshot" => {
            let mode = args
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("compact");
            let max_chars = args
                .get("maxChars")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_COMPACT_CHARS);
            let max_tokens = args
                .get("maxTokens")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_SNAPSHOT_TOKENS);
            match hub.snapshot(mode, max_chars, max_tokens).await {
                Ok(snapshot) if snapshot.rendered_prefix.trim().is_empty() => {
                    tool_text("No approved global memories yet.")
                }
                Ok(snapshot) => tool_text(&snapshot.rendered_prefix),
                Err(err) => tool_error(&err),
            }
        }
        "memory_search" => {
            let Some(query) = args.get("query").and_then(Value::as_str) else {
                return tool_error("memory_search requires a string 'query' argument");
            };
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_SEARCH_LIMIT);
            match hub.search(query, limit).await {
                Ok(hits) if hits.is_empty() => tool_text("Found 0 memories."),
                Ok(hits) => {
                    let mut out = format!("Found {} memories:\n", hits.len());
                    for hit in hits {
                        let snippet = hit.snippet.split_whitespace().collect::<Vec<_>>().join(" ");
                        out.push_str(&format!(
                            "- {} [{}/{}] {} — {}\n",
                            hit.memory.memory_id,
                            hit.memory.category.as_str(),
                            hit.memory.scope,
                            hit.memory.title,
                            snippet
                        ));
                    }
                    out.push_str("Call memory_get with ids to read full bodies.");
                    tool_text(&out)
                }
                Err(err) => tool_error(&err),
            }
        }
        "memory_get" => {
            let Some(arr) = args.get("ids").and_then(Value::as_array) else {
                return tool_error("memory_get requires an 'ids' array of UUID strings");
            };
            let mut ids = Vec::with_capacity(arr.len());
            for raw in arr {
                let Some(s) = raw.as_str() else {
                    return tool_error("each entry in 'ids' must be a UUID string");
                };
                match Uuid::parse_str(s.trim()) {
                    Ok(id) => ids.push(id),
                    Err(_) => return tool_error(&format!("invalid UUID: {s}")),
                }
            }
            match hub.batch_get(ids).await {
                Ok(records) if records.is_empty() => {
                    tool_text("No approved memories matched the requested IDs.")
                }
                Ok(records) => {
                    let mut out = String::new();
                    for (idx, m) in records.iter().enumerate() {
                        if idx > 0 {
                            out.push_str("\n---\n\n");
                        }
                        let valid_at = m
                            .valid_at
                            .map(|ts| ts.to_string())
                            .unwrap_or_else(|| "unknown".to_owned());
                        out.push_str(&format!(
                            "## [{}] {}\n- Category/Scope: {}/{}\n- Revision: {}\n- ValidAt: {}\n\n{}\n",
                            m.memory_id,
                            m.title,
                            m.category.as_str(),
                            m.scope,
                            m.revision,
                            valid_at,
                            m.body
                        ));
                    }
                    tool_text(&out)
                }
                Err(err) => tool_error(&err),
            }
        }
        "memory_propose" => {
            let Some(category_raw) = args.get("category").and_then(Value::as_str) else {
                return tool_error("memory_propose requires 'category'");
            };
            let Some(category) = MemoryCategory::parse(category_raw) else {
                return tool_error(
                    "invalid category; expected one of rule, preference, pitfall, decision",
                );
            };
            let Some(title) = args.get("title").and_then(Value::as_str) else {
                return tool_error("memory_propose requires 'title'");
            };
            let Some(body) = args.get("body").and_then(Value::as_str) else {
                return tool_error("memory_propose requires 'body'");
            };
            let scope = args
                .get("scope")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let supersedes_memory_id = match args.get("supersedesMemoryId").and_then(Value::as_str)
            {
                Some(raw) if !raw.trim().is_empty() => match Uuid::parse_str(raw.trim()) {
                    Ok(id) => Some(id),
                    Err(_) => return tool_error("supersedesMemoryId must be a valid UUID"),
                },
                _ => None,
            };
            let req = ProposeMemoryRequest {
                category,
                scope,
                title: title.to_owned(),
                body: body.to_owned(),
                source_session_id: None,
                supersedes_memory_id,
            };
            match hub.propose(&req).await {
                Ok(resp) => tool_text(&format!(
                    "Proposed memory {} (status: candidate). Pending ApprovalFreeze decision: {}",
                    resp.memory.memory_id, resp.decision.decision_id
                )),
                Err(err) => tool_error(&err),
            }
        }
        "lineage_tree" => match hub.lineage_tree().await {
            Ok(docs) if docs.is_empty() => tool_text("No lineage documents found."),
            Ok(docs) => {
                let mut out = format!("Lineage tree ({} documents):\n", docs.len());
                for d in docs {
                    let drift_tag = if d.drifted { " [DRIFTED]" } else { "" };
                    let parent = d
                        .parent_doc_id
                        .map(|p| format!(" parent={p}@r{}", d.parent_pinned_revision.unwrap_or(0)))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "- {} [{}/r{}] {} ({}){}{}\n",
                        d.doc_id,
                        d.kind.as_str(),
                        d.revision,
                        d.slug,
                        d.status.as_str(),
                        parent,
                        drift_tag
                    ));
                }
                tool_text(&out)
            }
            Err(err) => tool_error(&err),
        },
        "lineage_get" => {
            let doc_id = match parse_doc_id(&args) {
                Ok(id) => id,
                Err(msg) => return tool_error(&msg),
            };
            match hub.lineage_get(doc_id).await {
                Ok(d) => {
                    let drift_line = if d.drifted {
                        format!("DRIFTED: {}", d.drift_reasons.join("; "))
                    } else {
                        "aligned".to_owned()
                    };
                    tool_text(&format!(
                        "# {} ({})\n- docId: {}\n- kind: {}\n- status: {}\n- revision: {}\n- sha256: {}\n- drift: {}\n\n{}",
                        d.title,
                        d.slug,
                        d.doc_id,
                        d.kind.as_str(),
                        d.status.as_str(),
                        d.revision,
                        d.content_sha256,
                        drift_line,
                        d.body_markdown
                    ))
                }
                Err(err) => tool_error(&err),
            }
        }
        "lineage_upsert" => {
            let Some(slug) = args.get("slug").and_then(Value::as_str) else {
                return tool_error("lineage_upsert requires 'slug'");
            };
            let Some(kind_raw) = args.get("kind").and_then(Value::as_str) else {
                return tool_error("lineage_upsert requires 'kind'");
            };
            let Some(kind) = LineageDocKind::parse(kind_raw) else {
                return tool_error("invalid kind; expected one of idea, spec, plan, pr");
            };
            let Some(title) = args.get("title").and_then(Value::as_str) else {
                return tool_error("lineage_upsert requires 'title'");
            };
            let Some(body_markdown) = args.get("bodyMarkdown").and_then(Value::as_str) else {
                return tool_error("lineage_upsert requires 'bodyMarkdown'");
            };
            let parent_doc_id = match args.get("parentDocId").and_then(Value::as_str) {
                Some(raw) if !raw.trim().is_empty() => match Uuid::parse_str(raw.trim()) {
                    Ok(id) => Some(id),
                    Err(_) => return tool_error("parentDocId must be a valid UUID"),
                },
                _ => None,
            };
            let expected_revision = args.get("expectedRevision").and_then(Value::as_i64);
            let req = UpsertLineageDocRequest {
                slug: slug.to_owned(),
                kind,
                title: title.to_owned(),
                body_markdown: body_markdown.to_owned(),
                parent_doc_id,
                expected_revision,
            };
            match hub.lineage_upsert(&req).await {
                Ok(d) => tool_text(&format!(
                    "Saved lineage doc {} (slug: {}, kind: {}, status: {}, revision: {}, sha256: {})",
                    d.doc_id,
                    d.slug,
                    d.kind.as_str(),
                    d.status.as_str(),
                    d.revision,
                    d.content_sha256
                )),
                Err(err) => tool_error(&err),
            }
        }
        "lineage_check_drift" => {
            let doc_id = match parse_doc_id(&args) {
                Ok(id) => id,
                Err(msg) => return tool_error(&msg),
            };
            match hub.lineage_check_drift(doc_id).await {
                Ok(report) => {
                    if report.drifted {
                        tool_text(&format!(
                            "DRIFTED: {} (docId={}, r{}, status={})\nReasons:\n- {}",
                            report.slug,
                            report.doc_id,
                            report.revision,
                            report.status.as_str(),
                            report.reasons.join("\n- ")
                        ))
                    } else {
                        tool_text(&format!(
                            "ALIGNED: {} (docId={}, r{}, status={}, ancestors={})",
                            report.slug,
                            report.doc_id,
                            report.revision,
                            report.status.as_str(),
                            report.ancestors.len()
                        ))
                    }
                }
                Err(err) => tool_error(&err),
            }
        }
        "lineage_propose_freeze" => {
            let doc_id = match parse_doc_id(&args) {
                Ok(id) => id,
                Err(msg) => return tool_error(&msg),
            };
            match hub.lineage_propose_freeze(doc_id).await {
                Ok(resp) => tool_text(&format!(
                    "Proposed freeze for {} (docId={}, r{}). Pending ApprovalFreeze decision: {}",
                    resp.doc.slug, resp.doc.doc_id, resp.doc.revision, resp.decision.decision_id
                )),
                Err(err) => tool_error(&err),
            }
        }
        "lineage_toc" => {
            let doc_id = match parse_doc_id(&args) {
                Ok(id) => id,
                Err(msg) => return tool_error(&msg),
            };
            match hub.lineage_toc(doc_id).await {
                Ok(toc) => {
                    let mut out = format!(
                        "# TOC: {} ({}, r{}, ~{} tok)\n",
                        toc.title, toc.slug, toc.revision, toc.total_estimated_tokens
                    );
                    for s in toc.sections {
                        let indent = "  ".repeat(s.heading_level.saturating_sub(1) as usize);
                        out.push_str(&format!(
                            "{indent}- `{}`: {} (L{}-L{}, ~{} tok)\n",
                            s.section_slug, s.title, s.start_line, s.end_line, s.estimated_tokens
                        ));
                    }
                    tool_text(&out)
                }
                Err(err) => tool_error(&err),
            }
        }
        "lineage_read_section" => {
            let doc_id = match parse_doc_id(&args) {
                Ok(id) => id,
                Err(msg) => return tool_error(&msg),
            };
            let Some(slug) = args.get("sectionSlug").and_then(Value::as_str) else {
                return tool_error("lineage_read_section requires 'sectionSlug'");
            };
            let include_children = args
                .get("includeChildren")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            match hub
                .lineage_read_section(doc_id, slug, include_children)
                .await
            {
                Ok(read) => tool_text(&format!(
                    "# {} [{}] (r{}, L{}-L{})\n\n{}",
                    read.section.title,
                    read.section.section_slug,
                    read.doc_revision,
                    read.section.start_line,
                    if read.include_children {
                        read.section.subtree_end_line
                    } else {
                        read.section.end_line
                    },
                    read.markdown
                )),
                Err(err) => tool_error(&err),
            }
        }
        "lineage_patch_section" => {
            let doc_id = match parse_doc_id(&args) {
                Ok(id) => id,
                Err(msg) => return tool_error(&msg),
            };
            let Some(slug) = args.get("sectionSlug").and_then(Value::as_str) else {
                return tool_error("lineage_patch_section requires 'sectionSlug'");
            };
            let Some(expected_revision) = args.get("expectedRevision").and_then(Value::as_i64)
            else {
                return tool_error("lineage_patch_section requires integer 'expectedRevision'");
            };
            let Some(content) = args.get("content").and_then(Value::as_str) else {
                return tool_error("lineage_patch_section requires 'content'");
            };
            let summary = args
                .get("summary")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let req = PatchLineageSectionRequest {
                expected_revision,
                content: content.to_owned(),
                summary,
                include_children: false,
            };
            match hub.lineage_patch_section(doc_id, slug, &req).await {
                Ok(res) => {
                    let rebased = if res.concurrently_changed_sections.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " (rebased over unrelated changes: {})",
                            res.concurrently_changed_sections.join(", ")
                        )
                    };
                    tool_text(&format!(
                        "Patched section '{}' in {} ({}, now r{}){rebased}",
                        slug, res.doc.title, res.doc.doc_id, res.doc.revision
                    ))
                }
                Err(err) => tool_error(&err),
            }
        }
        "lineage_diff" => {
            let doc_id = match parse_doc_id(&args) {
                Ok(id) => id,
                Err(msg) => return tool_error(&msg),
            };
            let Some(from_revision) = args.get("fromRevision").and_then(Value::as_i64) else {
                return tool_error("lineage_diff requires integer 'fromRevision'");
            };
            let acknowledge = args
                .get("acknowledge")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            match hub.lineage_diff(doc_id, from_revision, acknowledge).await {
                Ok(diff) => {
                    if !diff.has_changes {
                        return tool_text(&format!(
                            "No changes between r{} and r{} for {}.",
                            diff.from_revision, diff.to_revision, diff.slug
                        ));
                    }
                    let mut out = format!(
                        "# Diff for {} (r{} -> r{})\n",
                        diff.slug, diff.from_revision, diff.to_revision
                    );
                    if !diff.added_sections.is_empty() {
                        out.push_str("\nAdded sections:\n");
                        for s in diff.added_sections {
                            out.push_str(&format!("- {} ({})\n", s.title, s.section_slug));
                        }
                    }
                    if !diff.removed_sections.is_empty() {
                        out.push_str("\nRemoved sections:\n");
                        for s in diff.removed_sections {
                            out.push_str(&format!("- {} ({})\n", s.title, s.section_slug));
                        }
                    }
                    for m in diff.modified_sections {
                        out.push_str(&format!(
                            "\n## Modified: {} ({})\n```diff\n{}\n```\n",
                            m.title, m.section_slug, m.unified_diff
                        ));
                    }
                    tool_text(&out)
                }
                Err(err) => tool_error(&err),
            }
        }
        other => match hub.call_hub_mcp(other, args).await {
            Ok(resp) => resp,
            Err(_) => tool_error(&format!("unknown tool: {other}")),
        },
    }
}

fn parse_doc_id(args: &Value) -> Result<Uuid, String> {
    let Some(raw) = args.get("docId").and_then(Value::as_str) else {
        return Err("missing required string 'docId'".to_owned());
    };
    Uuid::parse_str(raw.trim()).map_err(|_| format!("invalid docId UUID: {raw}"))
}

fn tool_text(text: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn tool_error(message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true
    })
}
