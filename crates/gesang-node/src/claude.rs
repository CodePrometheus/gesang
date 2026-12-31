//! Linux Claude Code adapter and race-safe permission bridge.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::BufReader,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use gesang_api::{
    DecisionKind, DecisionOpenPayload, DecisionOption, DecisionOptionStyle, DecisionSettlement,
    DecisionStatus, MemorySnapshotResponse, NodeTunnelClientFrame, RemoteSessionMessageView,
    RemoteSessionStatus, SessionAdapter, SyncSessionItem,
};
use jiff::Timestamp;
use serde_json::{Value, json};
use tokio::{
    process::Command,
    sync::{mpsc, oneshot},
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    credentials::load_hook_endpoint,
    error::{NodeError, Result},
    workspace::WorkspaceAllowlist,
};

const MAX_OBSERVED_TOOL_CALLS: usize = 256;
const DEFAULT_PERMISSION_TIMEOUT: Duration = Duration::from_secs(3600);
const MAX_TRANSCRIPT_TAIL_LIMIT: usize = 200;
const MEMORY_SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(800);
const MEMORY_SNAPSHOT_MAX_CHARS: u64 = 4_000;

#[derive(Clone, Debug, Default)]
enum MemorySnapshotCache {
    #[default]
    Unsynced,
    Synced {
        revision: i64,
        rendered_prefix: String,
    },
    Degraded {
        last_prefix: Option<String>,
        last_revision: i64,
        reason: String,
    },
}

/// Resolution payload forwarded from the Hub to a waiting `PermissionRequest` hook.
#[derive(Clone, Debug)]
pub struct PendingResolution {
    /// Selected option identifier (`allow`, `allow_session`, `deny`, or choice ID).
    pub option_id: Option<String>,
    /// Optional free-text response.
    pub free_text: Option<String>,
    /// Explicit boolean approval, if provided.
    pub approved: Option<bool>,
    /// Optional human-readable reason.
    pub reason: Option<String>,
}

#[derive(Clone, Debug)]
struct ObservedToolCall {
    tool_use_id: String,
    session_id: String,
    tool_name: String,
    prompt_id: Option<String>,
    tool_input: Value,
    claimed: bool,
}

#[derive(Debug)]
struct PendingPermission {
    external_ref: String,
    session_id: String,
    tool_use_id: String,
    tool_name: String,
    tool_input: Value,
    is_question: bool,
    options: Vec<DecisionOption>,
    mobile_answered: bool,
    responder: Option<oneshot::Sender<Value>>,
}

#[derive(Clone, Debug)]
struct TrackedClaudeSession {
    session_id: String,
    title: String,
    workspace: String,
    status: RemoteSessionStatus,
    transcript_path: Option<PathBuf>,
    last_message_preview: Option<String>,
}

#[derive(Debug, Default)]
struct BridgeState {
    observed_order: VecDeque<String>,
    observed: HashMap<String, ObservedToolCall>,
    pending_by_ref: HashMap<String, PendingPermission>,
    sessions: HashMap<String, TrackedClaudeSession>,
    background_pids: Vec<u32>,
}

impl BridgeState {
    fn record_pre_tool_use(&mut self, call: ObservedToolCall) {
        if self.observed.contains_key(&call.tool_use_id) {
            self.observed.insert(call.tool_use_id.clone(), call);
            return;
        }
        if self.observed_order.len() >= MAX_OBSERVED_TOOL_CALLS
            && let Some(oldest) = self.observed_order.pop_front()
        {
            self.observed.remove(&oldest);
        }
        self.observed_order.push_back(call.tool_use_id.clone());
        self.observed.insert(call.tool_use_id.clone(), call);
    }

    fn match_unique_unclaimed(
        &mut self,
        session_id: &str,
        tool_name: &str,
        prompt_id: Option<&str>,
        tool_input: &Value,
    ) -> Option<String> {
        let mut matches = Vec::new();
        for (id, call) in &self.observed {
            if call.claimed || call.session_id != session_id || call.tool_name != tool_name {
                continue;
            }
            let prompt_matches = match (call.prompt_id.as_deref(), prompt_id) {
                (Some(a), Some(b)) => a == b,
                (None, None) => true,
                _ => false,
            };
            if prompt_matches && call.tool_input == *tool_input {
                matches.push(id.clone());
            }
        }
        if matches.len() == 1 {
            let matched_id = matches.pop()?;
            if let Some(entry) = self.observed.get_mut(&matched_id) {
                entry.claimed = true;
            }
            Some(matched_id)
        } else {
            None
        }
    }
}

#[derive(Clone)]
struct HubMemoryClient {
    hub_url: String,
    node_token: Zeroizing<String>,
    http: reqwest::Client,
}

/// Race-safe permission bridge and session tracker for Claude Code hooks and CLI execution.
#[derive(Clone)]
pub struct ClaudeAdapter {
    claude_bin: String,
    allowlist: WorkspaceAllowlist,
    permission_timeout: Duration,
    state: Arc<Mutex<BridgeState>>,
    outbound_tx: mpsc::Sender<NodeTunnelClientFrame>,
    hub_memory: Option<HubMemoryClient>,
    memory_cache: Arc<std::sync::RwLock<MemorySnapshotCache>>,
    lineage_drifts: Arc<std::sync::RwLock<HashMap<String, Vec<gesang_api::LineageDriftAlert>>>>,
    runtime_policy: Arc<std::sync::RwLock<gesang_api::NodeRuntimePolicy>>,
}

impl std::fmt::Debug for ClaudeAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeAdapter")
            .field("claude_bin", &self.claude_bin)
            .field("permission_timeout", &self.permission_timeout)
            .finish_non_exhaustive()
    }
}

impl ClaudeAdapter {
    /// Creates a new [`ClaudeAdapter`] wired to the Hub outbound frame channel.
    #[must_use]
    pub fn new(
        claude_bin: String,
        allowlist: WorkspaceAllowlist,
        outbound_tx: mpsc::Sender<NodeTunnelClientFrame>,
    ) -> Self {
        Self {
            claude_bin,
            allowlist,
            permission_timeout: DEFAULT_PERMISSION_TIMEOUT,
            state: Arc::new(Mutex::new(BridgeState::default())),
            outbound_tx,
            hub_memory: None,
            memory_cache: Arc::new(std::sync::RwLock::new(MemorySnapshotCache::Unsynced)),
            lineage_drifts: Arc::new(std::sync::RwLock::new(HashMap::new())),
            runtime_policy: Arc::new(std::sync::RwLock::new(
                gesang_api::NodeRuntimePolicy::default(),
            )),
        }
    }

    /// Updates the live server-driven [`gesang_api::NodeRuntimePolicy`] used for `SessionStart` formatting.
    pub fn update_runtime_policy(&self, policy: gesang_api::NodeRuntimePolicy) {
        let mut guard = self
            .runtime_policy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = policy;
    }

    /// Updates the in-memory lineage drift alert cache pushed over the Hub WS tunnel.
    pub fn update_lineage_drifts(
        &self,
        session_key: String,
        alerts: Vec<gesang_api::LineageDriftAlert>,
    ) {
        let mut guard = self
            .lineage_drifts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if alerts.is_empty() {
            guard.remove(&session_key);
        } else {
            guard.insert(session_key, alerts);
        }
    }

    /// Formats any active cached drift alerts for immediate `< 5ms` hook context injection.
    #[must_use]
    pub fn active_lineage_drift_context(&self, session_key: &str) -> Option<String> {
        let guard = self
            .lineage_drifts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let alerts = guard.get(session_key).or_else(|| guard.get(""))?;
        if alerts.is_empty() {
            return None;
        }
        let mut lines = Vec::with_capacity(alerts.len());
        for a in alerts {
            let titles = if a.changed_section_titles.is_empty() {
                "multiple sections".to_owned()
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
                titles,
                a.doc_id,
                a.acked_revision,
            ));
        }
        Some(lines.join("\n"))
    }

    /// Updates the in-memory compact memory snapshot cache pushed over the Hub WS tunnel.
    pub fn update_memory_snapshot(&self, revision: i64, rendered_prefix: String) {
        let mut guard = self
            .memory_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = MemorySnapshotCache::Synced {
            revision,
            rendered_prefix,
        };
    }

    /// Marks the in-memory snapshot cache degraded while preserving any last known index.
    pub fn mark_memory_degraded(&self, reason: &str) {
        let mut guard = self
            .memory_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (last_prefix, last_revision) = match &*guard {
            MemorySnapshotCache::Synced {
                revision,
                rendered_prefix,
            } => (
                (!rendered_prefix.trim().is_empty()).then(|| rendered_prefix.clone()),
                *revision,
            ),
            MemorySnapshotCache::Degraded {
                last_prefix,
                last_revision,
                ..
            } => (last_prefix.clone(), *last_revision),
            MemorySnapshotCache::Unsynced => (None, 0),
        };
        *guard = MemorySnapshotCache::Degraded {
            last_prefix,
            last_revision,
            reason: reason.to_owned(),
        };
    }

    /// Configures optional fail-open Hub global memory injection on `SessionStart`.
    #[must_use]
    pub fn with_hub_memory(mut self, hub_url: String, node_token: Zeroizing<String>) -> Self {
        let trimmed = hub_url.trim().trim_end_matches('/').to_owned();
        if !trimmed.is_empty()
            && !node_token.trim().is_empty()
            && let Ok(http) = reqwest::Client::builder()
                .timeout(MEMORY_SNAPSHOT_TIMEOUT)
                .build()
        {
            self.hub_memory = Some(HubMemoryClient {
                hub_url: trimmed,
                node_token,
                http,
            });
        }
        self
    }

    /// Overrides the maximum duration a `PermissionRequest` hook blocks awaiting a mobile reply.
    #[must_use]
    pub fn with_permission_timeout(mut self, timeout: Duration) -> Self {
        self.permission_timeout = timeout;
        self
    }

    /// Returns `true` when `session_id` is currently tracked by this adapter.
    #[must_use]
    pub fn owns_session(&self, session_id: &str) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .contains_key(session_id)
    }

    /// Returns a snapshot of currently tracked Claude sessions.
    #[must_use]
    pub fn snapshot_sessions(&self) -> Vec<SyncSessionItem> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.sessions.values().map(session_to_sync_item).collect()
    }

    /// Handles a lifecycle hook event posted to `/hook/claude/lifecycle`.
    ///
    /// On main-thread `SessionStart`, fetches the owner-approved memory snapshot from the Hub
    /// with a 1.5s fail-open timeout and returns Claude Code `additionalContext` JSON when
    /// approved memories exist. All other events and failure paths return `{}`.
    pub async fn handle_lifecycle(&self, body: Value) -> Value {
        // Ignore background subagents completely.
        if body.get("agent_id").is_some_and(|v| !v.is_null()) {
            return json!({});
        }
        let event_name = body
            .get("hook_event_name")
            .or_else(|| body.get("event"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(session_id) = body
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
        else {
            return json!({});
        };
        let transcript_path = body
            .get("transcript_path")
            .and_then(Value::as_str)
            .map(PathBuf::from);
        let cwd = body.get("cwd").and_then(Value::as_str).unwrap_or("claude");
        let is_session_start = event_name == "SessionStart";

        let mut frames_to_send = Vec::new();
        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            match event_name {
                "SessionStart" => {
                    let entry = guard.sessions.entry(session_id.clone()).or_insert_with(|| {
                        TrackedClaudeSession {
                            session_id: session_id.clone(),
                            title: workspace_label(cwd),
                            workspace: cwd.to_owned(),
                            status: RemoteSessionStatus::Working,
                            transcript_path: transcript_path.clone(),
                            last_message_preview: None,
                        }
                    });
                    entry.status = RemoteSessionStatus::Working;
                    if transcript_path.is_some() {
                        entry.transcript_path = transcript_path;
                    }
                    frames_to_send.push(NodeTunnelClientFrame::SessionsSync {
                        sessions: vec![session_to_sync_item(entry)],
                        full_snapshot: false,
                    });
                }
                "UserPromptSubmit" => {
                    cancel_session_pendings(&mut guard, &session_id, &mut frames_to_send);
                    let entry = guard.sessions.entry(session_id.clone()).or_insert_with(|| {
                        TrackedClaudeSession {
                            session_id: session_id.clone(),
                            title: workspace_label(cwd),
                            workspace: cwd.to_owned(),
                            status: RemoteSessionStatus::Working,
                            transcript_path: transcript_path.clone(),
                            last_message_preview: None,
                        }
                    });
                    entry.status = RemoteSessionStatus::Working;
                    if let Some(prompt) = body.get("prompt").and_then(Value::as_str) {
                        entry.last_message_preview = Some(truncate_preview(prompt));
                    }
                    if transcript_path.is_some() {
                        entry.transcript_path = transcript_path;
                    }
                    frames_to_send.push(NodeTunnelClientFrame::SessionsSync {
                        sessions: vec![session_to_sync_item(entry)],
                        full_snapshot: false,
                    });
                }
                "PreToolUse" => {
                    let tool_use_id = body
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let tool_name = body
                        .get("tool_name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !tool_use_id.is_empty() && !tool_name.is_empty() {
                        let prompt_id = body
                            .get("prompt_id")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                        let tool_input = body.get("tool_input").cloned().unwrap_or(json!({}));
                        guard.record_pre_tool_use(ObservedToolCall {
                            tool_use_id: tool_use_id.to_owned(),
                            session_id: session_id.clone(),
                            tool_name: tool_name.to_owned(),
                            prompt_id,
                            tool_input,
                            claimed: false,
                        });
                    }
                    if let Some(entry) = guard.sessions.get_mut(&session_id)
                        && transcript_path.is_some()
                    {
                        entry.transcript_path = transcript_path;
                    }
                }
                "PostToolUse" | "PostToolUseFailure" => {
                    let tool_use_id = body
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !tool_use_id.is_empty() {
                        let matching_refs: Vec<String> = guard
                            .pending_by_ref
                            .iter()
                            .filter(|(_, p)| {
                                p.session_id == session_id && p.tool_use_id == tool_use_id
                            })
                            .map(|(k, _)| k.clone())
                            .collect();
                        for ext_ref in matching_refs {
                            if let Some(mut pending) = guard.pending_by_ref.remove(&ext_ref) {
                                // Cancel waiting HTTP hook if still open so Claude never blocks.
                                if let Some(tx) = pending.responder.take() {
                                    let _ = tx.send(json!({}));
                                }
                                let (status, winner) = if pending.mobile_answered {
                                    (DecisionStatus::Resolved, "mobile")
                                } else {
                                    (DecisionStatus::Superseded, "terminal")
                                };
                                frames_to_send.push(NodeTunnelClientFrame::DecisionSettled {
                                    decision_id: None,
                                    external_ref: ext_ref,
                                    status,
                                    resolution: DecisionSettlement {
                                        winner: winner.to_owned(),
                                        option_id: None,
                                        free_text: None,
                                        approved: None,
                                        reason: Some(event_name.to_owned()),
                                    },
                                });
                            }
                        }
                    }
                }
                "Stop" => {
                    let entry = guard.sessions.entry(session_id.clone()).or_insert_with(|| {
                        TrackedClaudeSession {
                            session_id: session_id.clone(),
                            title: workspace_label(cwd),
                            workspace: cwd.to_owned(),
                            status: RemoteSessionStatus::Done,
                            transcript_path: transcript_path.clone(),
                            last_message_preview: None,
                        }
                    });
                    entry.status = RemoteSessionStatus::Done;
                    if transcript_path.is_some() {
                        entry.transcript_path = transcript_path;
                    }
                    frames_to_send.push(NodeTunnelClientFrame::SessionsSync {
                        sessions: vec![session_to_sync_item(entry)],
                        full_snapshot: false,
                    });
                }
                "SessionEnd" => {
                    cancel_session_pendings(&mut guard, &session_id, &mut frames_to_send);
                    if let Some(entry) = guard.sessions.get_mut(&session_id) {
                        entry.status = RemoteSessionStatus::Done;
                        frames_to_send.push(NodeTunnelClientFrame::SessionsSync {
                            sessions: vec![session_to_sync_item(entry)],
                            full_snapshot: false,
                        });
                    }
                }
                _ => {}
            }
        }

        for frame in frames_to_send {
            let _ = self.outbound_tx.send(frame).await;
        }

        if is_session_start {
            return self.fetch_session_start_memory_hook().await;
        }
        if matches!(event_name, "PreToolUse" | "UserPromptSubmit")
            && let Some(ctx) = self.active_lineage_drift_context(&session_id)
        {
            return json!({
                "hookSpecificOutput": {
                    "hookEventName": event_name,
                    "additionalContext": ctx,
                }
            });
        }
        json!({})
    }

    async fn fetch_session_start_memory_hook(&self) -> Value {
        if memory_injection_disabled() {
            return json!({});
        }
        let cached = self
            .memory_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let policy = self
            .runtime_policy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match cached {
            MemorySnapshotCache::Synced {
                rendered_prefix, ..
            } => {
                if rendered_prefix.trim().is_empty() {
                    return json!({});
                }
                let formatted = if policy.session_start_header.trim().is_empty() {
                    rendered_prefix
                } else {
                    format!(
                        "{}\n\n{rendered_prefix}",
                        policy.session_start_header.trim()
                    )
                };
                return session_start_context_json(formatted);
            }
            MemorySnapshotCache::Unsynced | MemorySnapshotCache::Degraded { .. } => {}
        }

        let (last_prefix, last_revision, _reason) = match cached {
            MemorySnapshotCache::Degraded {
                last_prefix,
                last_revision,
                reason,
            } => (last_prefix, last_revision, Some(reason)),
            _ => (None, 0, None),
        };

        let Some(mem) = &self.hub_memory else {
            return json!({});
        };
        let url = format!("{}/v1/memory/snapshot", mem.hub_url);
        let resp = mem
            .http
            .get(&url)
            .bearer_auth(mem.node_token.as_str())
            .query(&[
                ("mode", "compact".to_owned()),
                ("maxChars", MEMORY_SNAPSHOT_MAX_CHARS.to_string()),
            ])
            .send()
            .await;
        if let Ok(resp) = resp
            && resp.status().is_success()
            && let Ok(snapshot) = resp.json::<MemorySnapshotResponse>().await
        {
            self.update_memory_snapshot(snapshot.revision, snapshot.rendered_prefix.clone());
            if snapshot.memories.is_empty() || snapshot.rendered_prefix.trim().is_empty() {
                return json!({});
            }
            let formatted = if policy.session_start_header.trim().is_empty() {
                snapshot.rendered_prefix
            } else {
                format!(
                    "{}\n\n{}",
                    policy.session_start_header.trim(),
                    snapshot.rendered_prefix
                )
            };
            return session_start_context_json(formatted);
        }

        let degraded = if let Some(prefix) = last_prefix {
            let banner = policy.session_start_degraded_banner.trim();
            if banner.contains("unreachable") {
                format!(
                    "[gesang] memory hub offline; using cached r{last_revision} index\n\n{prefix}"
                )
            } else {
                format!("{banner} (r{last_revision})\n\n{prefix}")
            }
        } else {
            policy.session_start_degraded_banner.trim().to_owned()
        };
        session_start_context_json(degraded)
    }

    /// Handles a blocking `PermissionRequest` hook with race-safe mobile/terminal arbitration.
    ///
    /// Returns `{}` immediately for background subagents, `ExitPlanMode`, ambiguous/unmatched
    /// tool calls, timeouts, or disconnected Hub tunnels so the terminal prompt never deadlocks.
    pub async fn handle_permission_request(&self, body: Value) -> Value {
        if body.get("agent_id").is_some_and(|v| !v.is_null()) {
            return json!({});
        }
        let tool_name = body
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if tool_name.is_empty() || tool_name == "ExitPlanMode" {
            return json!({});
        }
        let Some(session_id) = body
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
        else {
            return json!({});
        };
        let prompt_id = body.get("prompt_id").and_then(Value::as_str);
        let tool_input = body.get("tool_input").cloned().unwrap_or(json!({}));

        let (external_ref, decision_payload, rx) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(tool_use_id) =
                guard.match_unique_unclaimed(&session_id, tool_name, prompt_id, &tool_input)
            else {
                return json!({});
            };
            let is_question = tool_name == "AskUserQuestion";
            let (kind, options, allow_free_text) = if is_question {
                let opts = extract_question_options(&tool_input);
                (DecisionKind::Choice, opts, true)
            } else {
                (
                    DecisionKind::ToolPermission,
                    vec![
                        DecisionOption {
                            id: "allow".to_owned(),
                            label: "Allow once".to_owned(),
                            style: DecisionOptionStyle::Primary,
                        },
                        DecisionOption {
                            id: "allow_session".to_owned(),
                            label: "Allow for session".to_owned(),
                            style: DecisionOptionStyle::Secondary,
                        },
                        DecisionOption {
                            id: "deny".to_owned(),
                            label: "Deny".to_owned(),
                            style: DecisionOptionStyle::Destructive,
                        },
                    ],
                    false,
                )
            };
            let external_ref = format!("claude-perm:{session_id}:{tool_use_id}");
            let (tx, rx) = oneshot::channel();
            let summary = summarize_tool_request(tool_name, &tool_input);
            guard.pending_by_ref.insert(
                external_ref.clone(),
                PendingPermission {
                    external_ref: external_ref.clone(),
                    session_id: session_id.clone(),
                    tool_use_id,
                    tool_name: tool_name.to_owned(),
                    tool_input: tool_input.clone(),
                    is_question,
                    options: options.clone(),
                    mobile_answered: false,
                    responder: Some(tx),
                },
            );
            let payload = DecisionOpenPayload {
                external_ref: external_ref.clone(),
                session_id: session_id.clone(),
                kind,
                title: format!("Claude: {tool_name}"),
                summary,
                detail: json!({
                    "toolName": tool_name,
                    "toolInput": tool_input,
                    "cwd": body.get("cwd").cloned().unwrap_or(Value::Null),
                }),
                options,
                recommended_option_id: if is_question {
                    None
                } else {
                    Some("allow".to_owned())
                },
                allow_free_text,
                expires_at: None,
            };
            (external_ref, payload, rx)
        };

        if self
            .outbound_tx
            .send(NodeTunnelClientFrame::DecisionOpen {
                decision: Box::new(decision_payload),
            })
            .await
            .is_err()
        {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pending_by_ref
                .remove(&external_ref);
            return json!({});
        }

        match tokio::time::timeout(self.permission_timeout, rx).await {
            Ok(Ok(response)) => response,
            _ => {
                // Clean up and inform Hub that timeout fell back to terminal.
                let removed = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pending_by_ref
                    .remove(&external_ref);
                if removed.is_some() {
                    let _ = self
                        .outbound_tx
                        .send(NodeTunnelClientFrame::DecisionSettled {
                            decision_id: None,
                            external_ref,
                            status: DecisionStatus::Expired,
                            resolution: DecisionSettlement {
                                winner: "timeout".to_owned(),
                                option_id: None,
                                free_text: None,
                                approved: None,
                                reason: Some("permission request timed out".to_owned()),
                            },
                        })
                        .await;
                }
                json!({})
            }
        }
    }

    /// Attempts to apply a mobile `decision.resolve` frame to a pending Claude permission hook.
    ///
    /// Returns `true` if `external_ref` belonged to this adapter.
    pub fn resolve_decision(&self, external_ref: &str, resolution: PendingResolution) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pending) = guard.pending_by_ref.get_mut(external_ref) else {
            return false;
        };
        let Some(tx) = pending.responder.take() else {
            return true;
        };
        pending.mobile_answered = true;
        let response = format_hook_decision(pending, &resolution);
        let _ = tx.send(response);
        true
    }

    /// Cancels all waiting permission hooks (called when the Hub WebSocket disconnects).
    pub fn cancel_all_pending(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let keys: Vec<String> = guard.pending_by_ref.keys().cloned().collect();
        for key in keys {
            if let Some(mut pending) = guard.pending_by_ref.remove(&key)
                && let Some(tx) = pending.responder.take()
            {
                let _ = tx.send(json!({}));
            }
        }
    }

    /// Reads a bounded tail of messages from a recorded regular `.jsonl` transcript file.
    pub fn fetch_messages(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<RemoteSessionMessageView>> {
        let transcript_path = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .sessions
                .get(session_id)
                .and_then(|s| s.transcript_path.clone())
        };
        let Some(path) = transcript_path else {
            return Ok(Vec::new());
        };
        read_jsonl_transcript_tail(
            &path,
            limit.clamp(1, MAX_TRANSCRIPT_TAIL_LIMIT),
            &self.allowlist,
        )
    }

    /// Resumes an existing Claude session with a prompt via `claude -p --resume`.
    pub async fn send_message(&self, session_id: &str, text: &str) -> Result<Value> {
        validate_cli_identifier(session_id, "session_id")?;
        let resume_flag = format!("--resume={session_id}");
        let output = Command::new(&self.claude_bin)
            .args([
                "-p",
                &resume_flag,
                "--output-format=stream-json",
                "--verbose",
                "--",
                text,
            ])
            .output()
            .await
            .map_err(|err| NodeError::Adapter(format!("failed to invoke claude: {err}")))?;
        if !output.status.success() {
            return Err(NodeError::Adapter(format!(
                "claude exited with status {}",
                output.status
            )));
        }
        Ok(json!({ "ok": true, "sessionId": session_id }))
    }

    /// Spawns a new Claude session inside a strictly allowlisted workspace directory.
    ///
    /// When `background` is `true`, detaches stdio (`Stdio::null()`) and tracks the child PID so
    /// closing an interactive shell or SSH session does not terminate the running session.
    pub async fn spawn_session(
        &self,
        workspace: &str,
        prompt: &str,
        background: bool,
    ) -> Result<Value> {
        self.spawn_session_with_runtime(workspace, prompt, background, None)
            .await
    }

    /// Spawns a CLI agent session using the configured binary or an allowlisted runtime
    /// (`claude`, `codex`, or `gemini`) with `--` argument separation.
    pub async fn spawn_session_with_runtime(
        &self,
        workspace: &str,
        prompt: &str,
        background: bool,
        runtime: Option<&str>,
    ) -> Result<Value> {
        let canonical = self.allowlist.resolve(workspace)?;
        let (program, args, runtime_label) =
            resolve_cli_runtime(&self.claude_bin, runtime, prompt)?;
        if background {
            let mut child = Command::new(program)
                .current_dir(&canonical)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|err| {
                    NodeError::Adapter(format!("failed to spawn {runtime_label}: {err}"))
                })?;
            let pid = child.id();
            if let Some(p) = pid {
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .background_pids
                    .push(p);
            }
            let state = self.state.clone();
            tokio::spawn(async move {
                let _ = child.wait().await;
                if let Some(p) = pid {
                    state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .background_pids
                        .retain(|&existing| existing != p);
                }
            });
            return Ok(json!({
                "ok": true,
                "background": true,
                "pid": pid,
                "runtime": runtime_label,
                "workspace": canonical.to_string_lossy(),
            }));
        }
        let output = Command::new(program)
            .current_dir(&canonical)
            .args(&args)
            .output()
            .await
            .map_err(|err| NodeError::Adapter(format!("failed to spawn {runtime_label}: {err}")))?;
        if !output.status.success() {
            return Err(NodeError::Adapter(format!(
                "{runtime_label} spawn exited with status {}",
                output.status
            )));
        }
        Ok(json!({
            "ok": true,
            "runtime": runtime_label,
            "workspace": canonical.to_string_lossy(),
        }))
    }
}

fn resolve_cli_runtime<'a>(
    default_bin: &'a str,
    requested: Option<&'a str>,
    prompt: &'a str,
) -> Result<(&'a str, Vec<&'a str>, String)> {
    let default_stem = Path::new(default_bin)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("claude");
    let req_trimmed = requested.map(str::trim).filter(|s| !s.is_empty());

    let args_for = |name: &str| -> Vec<&'a str> {
        match name {
            "codex" => vec!["exec", "--", prompt],
            "gemini" => vec!["-p", "--", prompt],
            _ => vec![
                "-p",
                "--output-format=stream-json",
                "--verbose",
                "--",
                prompt,
            ],
        }
    };

    match req_trimmed {
        None => Ok((default_bin, args_for(default_stem), default_stem.to_owned())),
        Some(r) if r == default_stem => Ok((default_bin, args_for(default_stem), r.to_owned())),
        Some("claude") => Ok(("claude", args_for("claude"), "claude".to_owned())),
        Some("codex") => Ok(("codex", args_for("codex"), "codex".to_owned())),
        Some("gemini") => Ok(("gemini", args_for("gemini"), "gemini".to_owned())),
        Some(_) => Err(NodeError::InvalidConfig(
            "unsupported CLI runtime; allowed: claude, codex, gemini".into(),
        )),
    }
}

fn cancel_session_pendings(
    guard: &mut BridgeState,
    session_id: &str,
    frames_to_send: &mut Vec<NodeTunnelClientFrame>,
) {
    let keys: Vec<String> = guard
        .pending_by_ref
        .iter()
        .filter(|(_, p)| p.session_id == session_id)
        .map(|(k, _)| k.clone())
        .collect();
    for key in keys {
        if let Some(mut pending) = guard.pending_by_ref.remove(&key) {
            if let Some(tx) = pending.responder.take() {
                let _ = tx.send(json!({}));
            }
            frames_to_send.push(NodeTunnelClientFrame::DecisionSettled {
                decision_id: None,
                external_ref: pending.external_ref,
                status: DecisionStatus::Canceled,
                resolution: DecisionSettlement {
                    winner: "terminal".to_owned(),
                    option_id: None,
                    free_text: None,
                    approved: None,
                    reason: Some("session advanced or ended".to_owned()),
                },
            });
        }
    }
}

fn format_hook_decision(pending: &PendingPermission, resolution: &PendingResolution) -> Value {
    let choice = resolution.option_id.as_deref().unwrap_or("");
    let denied = choice == "deny" || resolution.approved == Some(false);
    if denied {
        let message = resolution
            .reason
            .clone()
            .or_else(|| resolution.free_text.clone())
            .unwrap_or_else(|| "Denied by owner via mobile client".to_owned());
        return json!({
            "hookSpecificOutput": {
                "hookEventName": "PermissionRequest",
                "decision": {
                    "behavior": "deny",
                    "message": message,
                }
            }
        });
    }

    if pending.is_question {
        let answer = resolution
            .free_text
            .clone()
            .or_else(|| {
                pending
                    .options
                    .iter()
                    .find(|o| o.id == choice)
                    .map(|o| o.label.clone())
            })
            .or_else(|| resolution.option_id.clone())
            .unwrap_or_default();
        let updated_input = if let Some(questions) = pending
            .tool_input
            .get("questions")
            .and_then(Value::as_array)
            && let Some(q0_text) = questions
                .first()
                .and_then(|q0| q0.get("question"))
                .and_then(Value::as_str)
        {
            let mut answers = serde_json::Map::new();
            answers.insert(q0_text.to_owned(), Value::String(answer));
            json!({
                "questions": questions,
                "answers": Value::Object(answers),
            })
        } else {
            json!({ "answer": answer })
        };
        return json!({
            "hookSpecificOutput": {
                "hookEventName": "PermissionRequest",
                "decision": {
                    "behavior": "allow",
                    "updatedInput": updated_input,
                }
            }
        });
    }

    let mut decision = json!({ "behavior": "allow" });
    let is_shell_tool = matches!(
        pending.tool_name.to_ascii_lowercase().as_str(),
        "bash" | "sh" | "zsh" | "shell" | "powershell" | "cmd"
    );
    if choice == "allow_session"
        && !is_shell_tool
        && let Some(obj) = decision.as_object_mut()
    {
        obj.insert(
            "updatedPermissions".to_owned(),
            json!([{ "type": "addRules", "rules": [{ "toolName": pending.tool_name }], "behavior": "allow", "destination": "session" }]),
        );
    }
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PermissionRequest",
            "decision": decision,
        }
    })
}

fn extract_question_options(tool_input: &Value) -> Vec<DecisionOption> {
    let raw_options = tool_input
        .get("questions")
        .and_then(Value::as_array)
        .and_then(|qs| qs.first())
        .and_then(|q0| q0.get("options"))
        .and_then(Value::as_array)
        .or_else(|| tool_input.get("options").and_then(Value::as_array));

    let mut out = Vec::new();
    if let Some(items) = raw_options {
        for (idx, item) in items.iter().enumerate() {
            if let Some(label) = item.as_str() {
                out.push(DecisionOption {
                    id: format!("opt_{idx}"),
                    label: label.to_owned(),
                    style: if idx == 0 {
                        DecisionOptionStyle::Primary
                    } else {
                        DecisionOptionStyle::Secondary
                    },
                });
            } else if let Some(label) = item.get("label").and_then(Value::as_str) {
                let id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("opt_{idx}"));
                out.push(DecisionOption {
                    id,
                    label: label.to_owned(),
                    style: if idx == 0 {
                        DecisionOptionStyle::Primary
                    } else {
                        DecisionOptionStyle::Secondary
                    },
                });
            }
        }
    }
    out
}

fn summarize_tool_request(tool_name: &str, tool_input: &Value) -> String {
    if let Some(q0_text) = tool_input
        .get("questions")
        .and_then(Value::as_array)
        .and_then(|qs| qs.first())
        .and_then(|q0| q0.get("question"))
        .and_then(Value::as_str)
    {
        return truncate_preview(q0_text);
    }
    if let Some(cmd) = tool_input.get("command").and_then(Value::as_str) {
        return format!("{tool_name}: {}", truncate_preview(cmd));
    }
    if let Some(path) = tool_input.get("file_path").and_then(Value::as_str) {
        return format!("{tool_name}: {path}");
    }
    if let Some(q) = tool_input.get("question").and_then(Value::as_str) {
        return truncate_preview(q);
    }
    tool_name.to_owned()
}

fn session_to_sync_item(s: &TrackedClaudeSession) -> SyncSessionItem {
    SyncSessionItem {
        session_id: s.session_id.clone(),
        adapter: SessionAdapter::CliAgent,
        runtime: Some("claude".to_owned()),
        title: s.title.clone(),
        workspace: s.workspace.clone(),
        branch: None,
        status: s.status,
        last_message_preview: s.last_message_preview.clone(),
        metadata: None,
    }
}

fn workspace_label(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_owned()
}

fn truncate_preview(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= 160 {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(157).collect();
        s.push_str("...");
        s
    }
}

const MAX_TRANSCRIPT_LINE_BYTES: u64 = 64 * 1024;

/// Rejects CLI identifiers that are empty, start with `-`, or contain control characters.
pub(crate) fn validate_cli_identifier(value: &str, label: &str) -> Result<()> {
    if value.is_empty()
        || value.starts_with('-')
        || value.chars().any(|c| c.is_control() || c == '\0')
    {
        return Err(NodeError::InvalidConfig(format!(
            "invalid {label} for CLI invocation"
        )));
    }
    Ok(())
}

fn read_jsonl_transcript_tail(
    path: &Path,
    limit: usize,
    allowlist: &WorkspaceAllowlist,
) -> Result<Vec<RemoteSessionMessageView>> {
    use std::io::BufRead as _;
    use std::io::Read as _;

    if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
        return Err(NodeError::InvalidConfig(
            "transcript path must be a .jsonl file".into(),
        ));
    }
    let meta = fs::symlink_metadata(path).map_err(|source| NodeError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(NodeError::InvalidConfig(
            "transcript path must be a regular non-symlink file".into(),
        ));
    }
    let canonical = fs::canonicalize(path).map_err(|source| NodeError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let in_claude_home = std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".claude"))
        .and_then(|p| fs::canonicalize(p).ok())
        .is_some_and(|root| canonical.starts_with(&root));
    let in_workspace_allowlist = canonical
        .parent()
        .is_some_and(|parent| allowlist.resolve(&parent.to_string_lossy()).is_ok());
    if !in_claude_home && !in_workspace_allowlist {
        return Err(NodeError::InvalidConfig(
            "transcript path is outside allowed directories".into(),
        ));
    }
    let file = fs::File::open(&canonical).map_err(|source| NodeError::Io {
        path: canonical.clone(),
        source,
    })?;
    let mut reader = BufReader::new(file);
    let mut ring = VecDeque::with_capacity(limit);
    let mut idx = 0_usize;
    loop {
        let mut line_bytes = Vec::new();
        let read = (&mut reader)
            .take(MAX_TRANSCRIPT_LINE_BYTES)
            .read_until(b'\n', &mut line_bytes)
            .unwrap_or(0);
        if read == 0 {
            break;
        }
        // Discard remainder of an oversized line safely without allocating.
        if line_bytes.len() as u64 >= MAX_TRANSCRIPT_LINE_BYTES && !line_bytes.ends_with(b"\n") {
            let mut sink = Vec::new();
            let _ = (&mut reader)
                .take(MAX_TRANSCRIPT_LINE_BYTES)
                .read_until(b'\n', &mut sink);
            idx += 1;
            continue;
        }
        let Ok(raw) = String::from_utf8(line_bytes) else {
            idx += 1;
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            idx += 1;
            continue;
        };
        idx += 1;
        let role = val
            .get("role")
            .or_else(|| val.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("message")
            .to_owned();
        let text = val
            .get("text")
            .or_else(|| val.get("message").and_then(|m| m.get("content")))
            .map(|v| {
                if let Some(s) = v.as_str() {
                    s.to_owned()
                } else {
                    v.to_string()
                }
            })
            .unwrap_or_default();
        let id = val
            .get("id")
            .or_else(|| val.get("uuid"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("line-{idx}"));
        let created_at = val
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<Timestamp>().ok());
        if ring.len() == limit {
            ring.pop_front();
        }
        ring.push_back(RemoteSessionMessageView {
            id,
            role,
            text,
            created_at,
        });
    }
    Ok(ring.into_iter().collect())
}

/// Lightweight client executed by Claude Code hooks (`gesang-node hook <event>`).
///
/// Reads JSON from stdin, forwards to the local loopback hook server with `X-Gesang-Hook-Token`,
/// and always falls back to `{}` on error/timeout so Claude never deadlocks.
pub async fn run_hook_client(state_dir: &Path, event: &str, stdin_bytes: &[u8]) -> String {
    let Ok(endpoint) = load_hook_endpoint(state_dir) else {
        return "{}".to_owned();
    };
    let route = if event == "permission-request" {
        "permission-request"
    } else {
        "lifecycle"
    };
    let url = format!("http://127.0.0.1:{}/hook/claude/{route}", endpoint.port);
    let mut payload: Value = serde_json::from_slice(stdin_bytes).unwrap_or_else(|_| json!({}));
    if let Some(obj) = payload.as_object_mut()
        && !obj.contains_key("hook_event_name")
    {
        obj.insert(
            "hook_event_name".to_owned(),
            Value::String(canonical_hook_event(event).to_owned()),
        );
    }
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(if route == "permission-request" {
            3610
        } else {
            2
        }))
        .build()
    {
        Ok(c) => c,
        Err(_) => return "{}".to_owned(),
    };
    match client
        .post(url)
        .header("X-Gesang-Hook-Token", endpoint.token.as_str())
        .json(&payload)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            if event == "session-start" && memory_injection_disabled() {
                "{}".to_owned()
            } else {
                resp.text().await.unwrap_or_else(|_| "{}".to_owned())
            }
        }
        _ => "{}".to_owned(),
    }
}

fn canonical_hook_event(slug: &str) -> &'static str {
    match slug {
        "session-start" => "SessionStart",
        "session-end" => "SessionEnd",
        "user-prompt-submit" => "UserPromptSubmit",
        "pre-tool-use" => "PreToolUse",
        "post-tool-use" => "PostToolUse",
        "post-tool-use-failure" => "PostToolUseFailure",
        "permission-request" => "PermissionRequest",
        "stop" => "Stop",
        "notification" => "Notification",
        _ => "Notification",
    }
}

/// Safely merges `gesang-node hook <event>` entries into a Claude Code `settings.json` object.
#[must_use]
pub fn merge_claude_hooks_settings(mut existing: Value, state_dir: &Path) -> Value {
    if !existing.is_object() {
        existing = json!({});
    }
    let hooks_obj = existing
        .as_object_mut()
        .map(|root| root.entry("hooks".to_owned()).or_insert_with(|| json!({})))
        .and_then(Value::as_object_mut);
    let Some(hooks_map) = hooks_obj else {
        return existing;
    };

    let events = [
        ("SessionStart", "session-start"),
        ("SessionEnd", "session-end"),
        ("UserPromptSubmit", "user-prompt-submit"),
        ("PreToolUse", "pre-tool-use"),
        ("PostToolUse", "post-tool-use"),
        ("PostToolUseFailure", "post-tool-use-failure"),
        ("PermissionRequest", "permission-request"),
        ("Stop", "stop"),
        ("Notification", "notification"),
    ];
    let state_arg = posix_single_quote(&state_dir.to_string_lossy());
    for (event_name, slug) in events {
        let cmd = format!("gesang-node hook {slug} --state-dir {state_arg}");
        let entry = hooks_map
            .entry(event_name.to_owned())
            .or_insert_with(|| json!([]));
        if let Some(arr) = entry.as_array_mut() {
            let already_installed = arr.iter().any(|item| {
                item.get("hooks")
                    .and_then(Value::as_array)
                    .is_some_and(|hs| {
                        hs.iter().any(|h| {
                            h.get("command")
                                .and_then(Value::as_str)
                                .is_some_and(|c| c.contains(&format!("gesang-node hook {slug}")))
                        })
                    })
            });
            if !already_installed {
                let mut hook_spec = json!({
                    "type": "command",
                    "command": cmd,
                });
                if event_name == "PermissionRequest"
                    && let Some(obj) = hook_spec.as_object_mut()
                {
                    obj.insert("timeout".to_owned(), json!(3600));
                }
                let mut wrapper = json!({
                    "hooks": [hook_spec]
                });
                if event_name == "SessionStart"
                    && let Some(obj) = wrapper.as_object_mut()
                {
                    obj.insert("matcher".to_owned(), json!("startup|compact"));
                }
                arr.push(wrapper);
            } else if event_name == "SessionStart" {
                for item in arr.iter_mut() {
                    let is_ours = item
                        .get("hooks")
                        .and_then(Value::as_array)
                        .is_some_and(|hs| {
                            hs.iter().any(|h| {
                                h.get("command")
                                    .and_then(Value::as_str)
                                    .is_some_and(|c| c.contains("gesang-node hook session-start"))
                            })
                        });
                    if is_ours && let Some(obj) = item.as_object_mut() {
                        obj.insert("matcher".to_owned(), json!("startup|compact"));
                    }
                }
            }
        }
    }
    existing
}

fn session_start_context_json(additional_context: String) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": additional_context,
        }
    })
}

fn memory_injection_disabled() -> bool {
    std::env::var("GESANG_MEMORY_INJECT").ok().is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off"
        )
    })
}

fn posix_single_quote(raw: &str) -> String {
    let escaped = raw.replace('\'', "'\\''");
    format!("'{escaped}'")
}

/// Writes or previews merged Claude Code hooks in `settings_path`.
pub fn install_claude_hooks(
    state_dir: &Path,
    settings_path: &Path,
    dry_run: bool,
) -> Result<Value> {
    let existing = if settings_path.exists() {
        let bytes = fs::read(settings_path).map_err(|source| NodeError::Io {
            path: settings_path.to_path_buf(),
            source,
        })?;
        serde_json::from_slice(&bytes)?
    } else {
        json!({})
    };
    let merged = merge_claude_hooks_settings(existing, state_dir);
    if !dry_run {
        if let Some(parent) = settings_path.parent() {
            fs::create_dir_all(parent).map_err(|source| NodeError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let tmp = settings_path.with_extension(format!("tmp-{}", Uuid::new_v4().simple()));
        let bytes = serde_json::to_vec_pretty(&merged)?;
        fs::write(&tmp, bytes).map_err(|source| NodeError::Io {
            path: tmp.clone(),
            source,
        })?;
        fs::rename(&tmp, settings_path).map_err(|source| NodeError::Io {
            path: settings_path.to_path_buf(),
            source,
        })?;
    }
    Ok(merged)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod runtime_tests {
    use super::*;

    #[test]
    fn resolve_cli_runtime_rejects_unallowlisted_binaries() {
        assert!(resolve_cli_runtime("claude", Some("sh"), "hi").is_err());
        assert!(resolve_cli_runtime("claude", Some("/bin/sh"), "hi").is_err());
        assert!(resolve_cli_runtime("claude", Some("curl"), "hi").is_err());
        let (prog, args, label) = resolve_cli_runtime("claude", Some("codex"), "hi").unwrap();
        assert_eq!(prog, "codex");
        assert_eq!(args, vec!["exec", "--", "hi"]);
        assert_eq!(label, "codex");
    }
}
