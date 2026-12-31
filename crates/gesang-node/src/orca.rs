//! macOS Orca CLI adapter for syncing chat/terminal sessions and bot `Needs you` items.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use gesang_api::{
    DecisionKind, DecisionOpenPayload, DecisionOption, DecisionOptionStyle, DecisionSettlement,
    DecisionStatus, NodeTunnelClientFrame, RemoteSessionMessageView, RemoteSessionStatus,
    SessionAdapter, SyncSessionItem,
};
use serde_json::{Value, json};
use tokio::{process::Command, sync::mpsc};
use uuid::Uuid;

use crate::{
    claude::PendingResolution,
    error::{NodeError, Result},
    workspace::WorkspaceAllowlist,
};

#[derive(Clone, Debug)]
struct CachedOrcaSession {
    adapter: SessionAdapter,
    terminal_handle: Option<String>,
    snapshot: SyncSessionItem,
}

#[derive(Clone, Debug)]
struct CachedOrcaItem {
    bot_name: Option<String>,
    item_number: i64,
    version: i64,
    option_labels: HashMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ExtractedBotQuestion {
    summary: Option<String>,
    context: Option<String>,
    options: Vec<DecisionOption>,
    recommended_option_id: Option<String>,
}

/// Adapter driving the local `orca` CLI for chat, terminal, and bot decision synchronization.
#[derive(Clone)]
pub struct OrcaAdapter {
    orca_bin: String,
    allowlist: WorkspaceAllowlist,
    outbound_tx: mpsc::Sender<NodeTunnelClientFrame>,
    sessions: Arc<Mutex<HashMap<String, CachedOrcaSession>>>,
    bot_items: Arc<Mutex<HashMap<String, CachedOrcaItem>>>,
}

impl std::fmt::Debug for OrcaAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrcaAdapter")
            .field("orca_bin", &self.orca_bin)
            .finish_non_exhaustive()
    }
}

impl OrcaAdapter {
    /// Creates a new [`OrcaAdapter`] using `orca_bin` (or `ORCA_CLI_COMMAND` / `"orca"`).
    #[must_use]
    pub fn new(
        orca_bin: String,
        allowlist: WorkspaceAllowlist,
        outbound_tx: mpsc::Sender<NodeTunnelClientFrame>,
    ) -> Self {
        Self {
            orca_bin,
            allowlist,
            outbound_tx,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            bot_items: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Resolves the default `orca` CLI binary path from `ORCA_CLI_COMMAND` or `"orca"`.
    #[must_use]
    pub fn default_bin() -> String {
        std::env::var("ORCA_CLI_COMMAND")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "orca".to_owned())
    }

    /// Returns `true` when `session_id` is currently owned by this adapter.
    #[must_use]
    pub fn owns_session(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(session_id)
    }

    /// Returns the number of cached Orca sessions.
    #[must_use]
    pub fn cached_session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns a snapshot of currently cached Orca sessions.
    #[must_use]
    pub fn snapshot_sessions(&self) -> Vec<SyncSessionItem> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(|entry| entry.snapshot.clone())
            .collect()
    }

    /// Runs `orca agent list --json` and returns normalized session snapshots.
    pub async fn poll_sessions(&self) -> Result<Vec<SyncSessionItem>> {
        let output = Command::new(&self.orca_bin)
            .args(["agent", "list", "--json"])
            .output()
            .await
            .map_err(|err| {
                NodeError::Adapter(format!("failed to invoke orca agent list: {err}"))
            })?;
        if !output.status.success() {
            return Err(NodeError::Adapter(format!(
                "orca agent list exited with status {}",
                output.status
            )));
        }
        let parsed: Value = serde_json::from_slice(&output.stdout)?;
        let root = parsed.get("result").unwrap_or(&parsed);
        let entries = root
            .get("agents")
            .and_then(Value::as_array)
            .or_else(|| root.as_array())
            .or_else(|| root.get("sessions").and_then(Value::as_array))
            .cloned()
            .unwrap_or_default();

        let (pane_to_handle, unique_worktree_to_handle) = self.fetch_terminal_handles().await;

        let mut items = Vec::with_capacity(entries.len());
        let mut cache = HashMap::with_capacity(entries.len());
        for entry in entries {
            let Some(session_id) = entry
                .get("orcaSessionId")
                .or_else(|| entry.get("sessionId"))
                .or_else(|| entry.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let kind_raw = entry
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("terminal");
            let adapter = if kind_raw.eq_ignore_ascii_case("chat") {
                SessionAdapter::WorkspaceChat
            } else {
                SessionAdapter::TerminalSession
            };
            let title = entry
                .get("title")
                .or_else(|| entry.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(session_id)
                .to_owned();
            let workspace = entry
                .get("workspace")
                .or_else(|| entry.get("workspaceName"))
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_owned();
            let branch = entry
                .get("branch")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let status_raw = entry
                .get("status")
                .or_else(|| entry.get("state"))
                .and_then(Value::as_str)
                .unwrap_or("idle");
            let status = map_orca_status(status_raw);
            let preview = entry
                .get("lastAssistantMessage")
                .or_else(|| entry.get("lastMessagePreview"))
                .or_else(|| entry.get("summary"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let terminal_handle = entry
                .get("terminalId")
                .or_else(|| entry.get("terminal"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| {
                    if adapter != SessionAdapter::TerminalSession {
                        return None;
                    }
                    entry
                        .get("paneKey")
                        .and_then(Value::as_str)
                        .and_then(|pk| pane_to_handle.get(pk).cloned())
                        .or_else(|| {
                            entry
                                .get("worktreeId")
                                .and_then(Value::as_str)
                                .and_then(|wt| unique_worktree_to_handle.get(wt).cloned())
                        })
                });

            let snapshot = SyncSessionItem {
                session_id: session_id.to_owned(),
                adapter,
                runtime: Some("orca".to_owned()),
                title,
                workspace,
                branch,
                status,
                last_message_preview: preview,
                metadata: None,
            };
            cache.insert(
                session_id.to_owned(),
                CachedOrcaSession {
                    adapter,
                    terminal_handle,
                    snapshot: snapshot.clone(),
                },
            );
            items.push(snapshot);
        }
        *self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = cache;
        Ok(items)
    }

    /// Best-effort lookup of live `term_...` handles indexed by `tabId:leafId` and unique `worktreeId`.
    async fn fetch_terminal_handles(&self) -> (HashMap<String, String>, HashMap<String, String>) {
        let mut by_pane = HashMap::new();
        let mut by_worktree: HashMap<String, Option<String>> = HashMap::new();
        let output = match Command::new(&self.orca_bin)
            .args(["terminal", "list", "--json"])
            .output()
            .await
        {
            Ok(out) if out.status.success() => out,
            _ => return (by_pane, HashMap::new()),
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&output.stdout) else {
            return (by_pane, HashMap::new());
        };
        let root = parsed.get("result").unwrap_or(&parsed);
        let terminals = root
            .get("terminals")
            .and_then(Value::as_array)
            .or_else(|| root.as_array())
            .cloned()
            .unwrap_or_default();
        for term in terminals {
            let Some(handle) = term
                .get("handle")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if let (Some(tab_id), Some(leaf_id)) = (
                term.get("tabId").and_then(Value::as_str),
                term.get("leafId").and_then(Value::as_str),
            ) {
                by_pane.insert(format!("{tab_id}:{leaf_id}"), handle.to_owned());
            }
            if let Some(worktree_id) = term.get("worktreeId").and_then(Value::as_str) {
                by_worktree
                    .entry(worktree_id.to_owned())
                    .and_modify(|slot| *slot = None)
                    .or_insert_with(|| Some(handle.to_owned()));
            }
        }
        let unique_worktree = by_worktree
            .into_iter()
            .filter_map(|(wt, maybe_handle)| maybe_handle.map(|h| (wt, h)))
            .collect();
        (by_pane, unique_worktree)
    }

    /// Best-effort enumeration of non-paused bots via `orca bot list --json`.
    async fn list_active_bots(&self) -> Vec<String> {
        let output = match Command::new(&self.orca_bin)
            .args(["bot", "list", "--json"])
            .output()
            .await
        {
            Ok(out) if out.status.success() => out,
            _ => return Vec::new(),
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&output.stdout) else {
            return Vec::new();
        };
        let root = parsed.get("result").unwrap_or(&parsed);
        let bots = root
            .get("bots")
            .and_then(Value::as_array)
            .or_else(|| root.as_array())
            .cloned()
            .unwrap_or_default();
        let mut names = Vec::new();
        for bot in bots {
            if bot.get("paused").and_then(Value::as_bool).unwrap_or(false) {
                continue;
            }
            if let Some(name) = bot
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                names.push(name.to_owned());
            }
        }
        names
    }

    /// Best-effort sync of open Orca bot `Needs you` items as unified decision cards.
    pub async fn poll_bot_items(&self) {
        let bots = self.list_active_bots().await;
        let targets: Vec<Option<String>> = if bots.is_empty() {
            vec![None]
        } else {
            bots.into_iter().map(Some).collect()
        };

        let mut new_decisions = Vec::new();
        let mut active_external_refs = Vec::new();
        let mut all_polls_ok = true;
        for bot_name in targets {
            let mut cmd = Command::new(&self.orca_bin);
            if let Some(name) = &bot_name {
                cmd.args([
                    "bot",
                    "item",
                    "list",
                    "--bot",
                    name,
                    "--status",
                    "needs-you",
                    "--json",
                ]);
            } else {
                cmd.args(["bot", "item", "list", "--json"]);
            }
            let output = match cmd.output().await {
                Ok(out) if out.status.success() => out,
                _ => {
                    all_polls_ok = false;
                    continue;
                }
            };
            let Ok(parsed) = serde_json::from_slice::<Value>(&output.stdout) else {
                all_polls_ok = false;
                continue;
            };
            let root = parsed.get("result").unwrap_or(&parsed);
            let entries = root
                .get("items")
                .and_then(Value::as_array)
                .or_else(|| root.as_array())
                .cloned()
                .unwrap_or_default();

            let mut cache = self
                .bot_items
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for item in entries {
                let status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if status != "needs_you" && status != "needs-you" && status != "open" {
                    continue;
                }
                let Some(num) = item
                    .get("number")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_i64)
                else {
                    continue;
                };
                let version = item.get("version").and_then(Value::as_i64).unwrap_or(1);
                let external_ref = match &bot_name {
                    Some(name) => format!("orca-item:{name}:{num}:{version}"),
                    None => format!("orca-item:{num}:{version}"),
                };
                active_external_refs.push(external_ref.clone());
                if cache.contains_key(&external_ref) {
                    continue;
                }
                let raw_title = item
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("Bot item");
                let title = match &bot_name {
                    Some(name) => format!("[{name}] {raw_title}"),
                    None => raw_title.to_owned(),
                };
                let extracted = extract_bot_item_question(&item);
                let summary = extracted.summary.unwrap_or_else(|| title.clone());
                let detail = build_compact_bot_item_detail(
                    &item,
                    bot_name.as_deref(),
                    num,
                    extracted.context.as_deref(),
                );
                let session_id = item
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| match &bot_name {
                        Some(name) => format!("orca-item:{name}:{num}"),
                        None => format!("orca-item:{num}"),
                    });

                let kind = if extracted.options.is_empty() {
                    DecisionKind::Freeform
                } else {
                    DecisionKind::Choice
                };
                let option_labels = extracted
                    .options
                    .iter()
                    .map(|opt| (opt.id.clone(), opt.label.clone()))
                    .collect();
                cache.insert(
                    external_ref.clone(),
                    CachedOrcaItem {
                        bot_name: bot_name.clone(),
                        item_number: num,
                        version,
                        option_labels,
                    },
                );
                new_decisions.push(DecisionOpenPayload {
                    external_ref,
                    session_id,
                    kind,
                    title,
                    summary,
                    detail,
                    options: extracted.options,
                    recommended_option_id: extracted.recommended_option_id,
                    allow_free_text: true,
                    expires_at: None,
                });
            }
        }

        for decision in new_decisions {
            let _ = self
                .outbound_tx
                .send(NodeTunnelClientFrame::DecisionOpen {
                    decision: Box::new(decision),
                })
                .await;
        }

        if all_polls_ok {
            let active_set: std::collections::HashSet<&str> =
                active_external_refs.iter().map(String::as_str).collect();
            {
                let mut cache = self
                    .bot_items
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache.retain(|k, _| active_set.contains(k.as_str()));
            }
            let _ = self
                .outbound_tx
                .send(NodeTunnelClientFrame::DecisionsReconcile {
                    prefixes: vec!["orca:item:".to_owned(), "orca-item:".to_owned()],
                    active_external_refs,
                })
                .await;
        }
    }

    /// Resolves an Orca bot `Needs you` item if `external_ref` matches a cached item.
    ///
    /// On success, evicts the item from the local cache and emits `DecisionSettled` so the Hub
    /// transitions the decision card out of `pending`.
    pub async fn resolve_decision(
        &self,
        decision_id: Option<Uuid>,
        external_ref: &str,
        resolution: &PendingResolution,
    ) -> Option<Result<()>> {
        let cached = self
            .bot_items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(external_ref)
            .cloned()?;
        let base_comment = resolution
            .free_text
            .clone()
            .or_else(|| {
                resolution.option_id.as_ref().map(|opt_id| {
                    cached
                        .option_labels
                        .get(opt_id)
                        .cloned()
                        .unwrap_or_else(|| opt_id.clone())
                })
            })
            .or_else(|| resolution.reason.clone())
            .unwrap_or_else(|| "Resolved via mobile client".to_owned());
        let comment = if resolution.approved == Some(false) {
            format!("Rejected via mobile: {base_comment}")
        } else {
            base_comment
        };
        let mut cmd = Command::new(&self.orca_bin);
        cmd.args(["bot", "item", "set", &cached.item_number.to_string()]);
        if let Some(bot_name) = &cached.bot_name {
            if let Err(err) = crate::claude::validate_cli_identifier(bot_name, "bot_name") {
                return Some(Err(err));
            }
            cmd.arg(format!("--bot={bot_name}"));
        }
        cmd.args([
            format!("--expected-version={}", cached.version),
            "--status=in-progress".to_owned(),
            format!("--comment={comment}"),
        ]);
        let output = cmd.output().await.map_err(|err| {
            NodeError::Adapter(format!("failed to invoke orca bot item set: {err}"))
        });
        match output {
            Ok(out) if out.status.success() => {
                self.bot_items
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(external_ref);
                let _ = self
                    .outbound_tx
                    .send(NodeTunnelClientFrame::DecisionSettled {
                        decision_id,
                        external_ref: external_ref.to_owned(),
                        status: DecisionStatus::Resolved,
                        resolution: DecisionSettlement {
                            winner: "mobile".to_owned(),
                            option_id: resolution.option_id.clone(),
                            free_text: resolution.free_text.clone(),
                            approved: resolution.approved,
                            reason: resolution.reason.clone(),
                        },
                    })
                    .await;
                Some(Ok(()))
            }
            Ok(out) => Some(Err(NodeError::Adapter(format!(
                "orca bot item set exited with status {}",
                out.status
            )))),
            Err(err) => Some(Err(err)),
        }
    }

    /// Fetches transcript entries for an Orca chat or terminal session.
    pub async fn fetch_messages(
        &self,
        session_id: &str,
        limit: u64,
    ) -> Result<Vec<RemoteSessionMessageView>> {
        let cached = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .cloned();
        let (use_terminal, handle) = match cached {
            Some(c)
                if c.adapter == SessionAdapter::TerminalSession && c.terminal_handle.is_some() =>
            {
                (true, c.terminal_handle.unwrap_or_default())
            }
            _ => (false, session_id.to_owned()),
        };

        let output = if use_terminal {
            Command::new(&self.orca_bin)
                .args([
                    "terminal",
                    "read",
                    &format!("--terminal={handle}"),
                    "--screen",
                    "--json",
                ])
                .output()
                .await
        } else {
            crate::claude::validate_cli_identifier(session_id, "session_id")?;
            Command::new(&self.orca_bin)
                .args([
                    "agent",
                    "read",
                    &format!("--limit={limit}"),
                    "--json",
                    "--",
                    session_id,
                ])
                .output()
                .await
        }
        .map_err(|err| NodeError::Adapter(format!("failed to read orca session: {err}")))?;

        if !output.status.success() {
            return Err(NodeError::Adapter(format!(
                "orca read exited with status {}",
                output.status
            )));
        }
        let parsed: Value = serde_json::from_slice(&output.stdout)?;
        let root = parsed.get("result").unwrap_or(&parsed);
        if let Some(arr) = root
            .get("entries")
            .and_then(Value::as_array)
            .or_else(|| root.get("messages").and_then(Value::as_array))
            .or_else(|| root.as_array())
        {
            let mut out = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let kind = item
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("message");
                if kind == "tool" {
                    let name = item.get("name").and_then(Value::as_str).unwrap_or("tool");
                    let state = item
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    let text = item
                        .get("text")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("[tool: {name} ({state})]"));
                    let id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("entry-{idx}"));
                    out.push(RemoteSessionMessageView {
                        id,
                        role: "tool".to_owned(),
                        text,
                        created_at: None,
                    });
                } else if let Ok(msg) =
                    serde_json::from_value::<RemoteSessionMessageView>(item.clone())
                {
                    out.push(msg);
                } else {
                    let text = item
                        .get("text")
                        .or_else(|| item.get("content"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let role = item
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("assistant")
                        .to_owned();
                    let id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("msg-{idx}"));
                    out.push(RemoteSessionMessageView {
                        id,
                        role,
                        text,
                        created_at: None,
                    });
                }
            }
            return Ok(out);
        }
        if let Some(screen) = root
            .get("screen")
            .or_else(|| root.get("output"))
            .and_then(Value::as_str)
        {
            return Ok(vec![RemoteSessionMessageView {
                id: "screen-0".to_owned(),
                role: "system".to_owned(),
                text: screen.to_owned(),
                created_at: None,
            }]);
        }
        Ok(Vec::new())
    }

    /// Sends a message to an Orca chat or terminal session.
    pub async fn send_message(&self, session_id: &str, text: &str) -> Result<Value> {
        let cached = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .cloned();
        let output = match cached {
            Some(c)
                if c.adapter == SessionAdapter::TerminalSession && c.terminal_handle.is_some() =>
            {
                let handle = c.terminal_handle.unwrap_or_default();
                crate::claude::validate_cli_identifier(&handle, "terminal_handle")?;
                Command::new(&self.orca_bin)
                    .args([
                        "terminal",
                        "send",
                        &format!("--terminal={handle}"),
                        &format!("--text={text}"),
                        "--enter",
                        "--json",
                    ])
                    .output()
                    .await
            }
            _ => {
                crate::claude::validate_cli_identifier(session_id, "session_id")?;
                Command::new(&self.orca_bin)
                    .args(["agent", "send", "--json", "--", session_id, text])
                    .output()
                    .await
            }
        }
        .map_err(|err| NodeError::Adapter(format!("failed to send to orca: {err}")))?;

        if !output.status.success() {
            return Err(NodeError::Adapter(format!(
                "orca send exited with status {}",
                output.status
            )));
        }
        Ok(json!({ "ok": true, "sessionId": session_id }))
    }

    /// Spawns a new Orca agent inside a strictly allowlisted workspace directory.
    ///
    /// Uses `orca agent launch --agent <agent> --worktree path:<canonical> --prompt <prompt> --json`.
    pub async fn spawn_session(
        &self,
        workspace: &str,
        prompt: &str,
        agent: Option<&str>,
    ) -> Result<Value> {
        let canonical = self.allowlist.resolve(workspace)?;
        let agent_id = agent
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("claude");
        if !agent_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(NodeError::InvalidConfig(
                "invalid agent identifier for orca launch".into(),
            ));
        }
        let worktree_arg = format!("path:{}", canonical.to_string_lossy());
        let output = Command::new(&self.orca_bin)
            .args([
                "agent",
                "launch",
                &format!("--agent={agent_id}"),
                &format!("--worktree={worktree_arg}"),
                &format!("--prompt={prompt}"),
                "--json",
            ])
            .output()
            .await
            .map_err(|err| NodeError::Adapter(format!("failed to launch orca agent: {err}")))?;
        if !output.status.success() {
            return Err(NodeError::Adapter(format!(
                "orca agent launch exited with status {}",
                output.status
            )));
        }
        Ok(json!({ "ok": true, "workspace": canonical.to_string_lossy(), "agent": agent_id }))
    }
}

fn non_empty_str(val: Option<&Value>) -> Option<String> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn build_compact_bot_item_detail(
    item: &Value,
    bot_name: Option<&str>,
    item_number: i64,
    context: Option<&str>,
) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("source".to_owned(), Value::String("orca_item".to_owned()));
    if let Some(name) = bot_name.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("botName".to_owned(), Value::String(name.to_owned()));
    }
    map.insert("itemNumber".to_owned(), json!(item_number));
    if let Some(ctx) = context.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("context".to_owned(), Value::String(ctx.to_owned()));
    }
    if let Some(done_means) = non_empty_str(item.get("doneMeans")) {
        map.insert("doneMeans".to_owned(), Value::String(done_means));
    }
    Value::Object(map)
}

fn extract_bot_item_question(item: &Value) -> ExtractedBotQuestion {
    if let Some(q_obj) = item.get("question") {
        let first_decision = q_obj
            .get("decisions")
            .and_then(Value::as_array)
            .and_then(|ds| ds.first());
        let first_legacy_q = q_obj
            .get("questions")
            .and_then(Value::as_array)
            .and_then(|qs| qs.first());

        let summary = first_decision
            .and_then(|d0| non_empty_str(d0.get("question")))
            .or_else(|| non_empty_str(q_obj.get("prompt")))
            .or_else(|| first_legacy_q.and_then(|q0| non_empty_str(q0.get("prompt"))))
            .or_else(|| non_empty_str(q_obj.get("gist")))
            .or_else(|| non_empty_str(q_obj.get("text")))
            .or_else(|| non_empty_str(item.get("summary")))
            .or_else(|| non_empty_str(item.get("body")));

        let context = non_empty_str(q_obj.get("gist"))
            .filter(|gist| summary.as_deref() != Some(gist.as_str()));

        let raw_opts = first_decision
            .and_then(|d0| d0.get("replies").and_then(Value::as_array))
            .or_else(|| q_obj.get("options").and_then(Value::as_array))
            .or_else(|| first_legacy_q.and_then(|q0| q0.get("options").and_then(Value::as_array)))
            .or_else(|| item.get("options").and_then(Value::as_array));

        let (options, recommended_option_id) = parse_option_array(raw_opts);
        return ExtractedBotQuestion {
            summary,
            context,
            options,
            recommended_option_id,
        };
    }

    let summary = non_empty_str(item.get("summary")).or_else(|| non_empty_str(item.get("body")));
    let (options, recommended_option_id) =
        parse_option_array(item.get("options").and_then(Value::as_array));
    ExtractedBotQuestion {
        summary,
        context: None,
        options,
        recommended_option_id,
    }
}

fn parse_option_array(raw: Option<&Vec<Value>>) -> (Vec<DecisionOption>, Option<String>) {
    let Some(arr) = raw else {
        return (Vec::new(), None);
    };
    let mut parsed = Vec::new();
    let mut recommended_idx: Option<usize> = None;

    for (i, o) in arr.iter().enumerate() {
        let Some(label) = o
            .as_str()
            .or_else(|| o.get("label").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let id = o
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("opt_{i}"));
        let is_recommended = o
            .get("recommended")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if is_recommended && recommended_idx.is_none() {
            recommended_idx = Some(parsed.len());
        }
        parsed.push((id, label.to_owned()));
    }

    let primary_idx = recommended_idx.unwrap_or(0);
    let recommended_option_id =
        recommended_idx.and_then(|idx| parsed.get(idx).map(|(id, _)| id.clone()));
    let options = parsed
        .into_iter()
        .enumerate()
        .map(|(idx, (id, label))| DecisionOption {
            id,
            label,
            style: if idx == primary_idx {
                DecisionOptionStyle::Primary
            } else {
                DecisionOptionStyle::Secondary
            },
        })
        .collect();
    (options, recommended_option_id)
}

fn map_orca_status(raw: &str) -> RemoteSessionStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "working" | "running" | "busy" => RemoteSessionStatus::Working,
        "blocked" | "waiting" | "needs_decision" | "needs_you" | "needs-you" => {
            RemoteSessionStatus::NeedsDecision
        }
        "done" | "completed" | "finished" => RemoteSessionStatus::Done,
        "failed" | "error" => RemoteSessionStatus::Failed,
        _ => RemoteSessionStatus::Idle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_bot_item_question_handles_real_orca_decisions_and_compact_detail() {
        let item = json!({
            "number": 42,
            "version": 3,
            "status": "needs-you",
            "title": "Approve release channel",
            "doneMeans": "Release channel selected and CI triggered",
            "links": [{ "url": "https://example.invalid/pr/1" }],
            "dispatches": [{ "id": "ctx_ignored" }],
            "assignee": "bot-release",
            "uid": "uid_secret_shape",
            "question": {
                "gist": "All smoke tests passed on staging with zero regressions.",
                "text": "Fallback question text",
                "decisions": [
                    {
                        "question": "Which channel should we publish to?",
                        "replies": [
                            { "label": "Hold for tomorrow" },
                            { "label": "Ship to beta now", "recommended": true },
                            { "label": "Skip release" }
                        ]
                    }
                ]
            }
        });

        let extracted = extract_bot_item_question(&item);
        assert_eq!(
            extracted.summary.as_deref(),
            Some("Which channel should we publish to?")
        );
        assert_eq!(
            extracted.context.as_deref(),
            Some("All smoke tests passed on staging with zero regressions.")
        );
        assert_eq!(extracted.options.len(), 3);
        assert_eq!(extracted.recommended_option_id.as_deref(), Some("opt_1"));
        assert_eq!(extracted.options[0].style, DecisionOptionStyle::Secondary);
        assert_eq!(extracted.options[1].style, DecisionOptionStyle::Primary);
        assert_eq!(extracted.options[1].label, "Ship to beta now");

        let detail = build_compact_bot_item_detail(
            &item,
            Some("release-bot"),
            42,
            extracted.context.as_deref(),
        );
        assert_eq!(detail["source"], "orca_item");
        assert_eq!(detail["botName"], "release-bot");
        assert_eq!(detail["itemNumber"], 42);
        assert_eq!(
            detail["context"],
            "All smoke tests passed on staging with zero regressions."
        );
        assert_eq!(
            detail["doneMeans"],
            "Release channel selected and CI triggered"
        );
        assert!(detail.get("links").is_none());
        assert!(detail.get("dispatches").is_none());
        assert!(detail.get("assignee").is_none());
        assert!(detail.get("uid").is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resolve_decision_forwards_human_option_label_to_orca()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("gesang-orca-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        let args_log = dir.join("args.log");
        let fake_orca = dir.join("fake-orca");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n",
            args_log.display()
        );
        std::fs::write(&fake_orca, script)?;
        let mut perms = std::fs::metadata(&fake_orca)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_orca, perms)?;

        let (tx, mut rx) = mpsc::channel(4);
        let adapter = OrcaAdapter::new(
            fake_orca.to_string_lossy().into_owned(),
            WorkspaceAllowlist::from_roots(&[])?,
            tx,
        );
        let mut option_labels = HashMap::new();
        option_labels.insert("opt_1".to_owned(), "Ship to beta now".to_owned());
        adapter
            .bot_items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                "orca-item:release-bot:42:3".to_owned(),
                CachedOrcaItem {
                    bot_name: Some("release-bot".to_owned()),
                    item_number: 42,
                    version: 3,
                    option_labels,
                },
            );

        let res = adapter
            .resolve_decision(
                None,
                "orca-item:release-bot:42:3",
                &PendingResolution {
                    option_id: Some("opt_1".to_owned()),
                    free_text: None,
                    approved: Some(true),
                    reason: None,
                },
            )
            .await
            .ok_or("cached item did not match")?;
        assert!(res.is_ok(), "expected resolve_decision Ok, got {res:?}");

        let logged = std::fs::read_to_string(&args_log)?;
        assert!(
            logged.contains("--comment=Ship to beta now"),
            "expected human label in orca args, got: {logged}"
        );
        assert!(
            !logged.contains("--comment=opt_1"),
            "option_id must not leak as comment: {logged}"
        );
        assert!(rx.try_recv().is_ok());
        Ok(())
    }
}
