//! Outbound WebSocket tunnel client with exponential backoff, heartbeats, and adapter dispatch.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use futures_util::{SinkExt as _, StreamExt as _};
use gesang_api::{
    EnrollNodeRequest, EnrollNodeResponse, NodeOs, NodeTunnelClientFrame, NodeTunnelServerFrame,
    SessionAdapter,
};
use jiff::Timestamp;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, watch};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        Message,
        client::IntoClientRequest as _,
        http::{HeaderValue, header},
    },
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    claude::{ClaudeAdapter, PendingResolution},
    credentials::{NodeCredentials, save_credentials},
    error::{NodeError, Result},
    hook_server::start_hook_server,
    orca::OrcaAdapter,
    workspace::WorkspaceAllowlist,
};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(25);
const INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const DEFAULT_SESSION_SYNC_INTERVAL: Duration = Duration::from_secs(5);

/// Selection of local runtime drivers enabled inside `gesang-node run`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterMode {
    /// Enable the universal CLI/hook runtime on all OSes, plus the workspace multiplexer
    /// bridge whenever its binary is available on `PATH`.
    Auto,
    /// Enable only the workspace chat/terminal multiplexer bridge.
    Orca,
    /// Enable only the standalone CLI & lifecycle-hook agent runtime.
    Claude,
    /// Enable both workspace multiplexer and CLI/hook runtimes unconditionally.
    Both,
}

/// Checks whether a binary exists as an executable file on `PATH` (or as a direct path).
#[must_use]
pub fn binary_available(bin: &str) -> bool {
    let trimmed = bin.trim();
    if trimmed.is_empty() {
        return false;
    }
    let direct = Path::new(trimmed);
    if direct.components().count() > 1 {
        return direct.is_file();
    }
    std::env::var_os("PATH").is_some_and(|path_var| {
        std::env::split_paths(&path_var).any(|dir| dir.join(trimmed).is_file())
    })
}

/// Detects installed local agent CLI runtimes without assuming any OS/vendor coupling.
#[must_use]
pub fn detect_local_runtimes(extra_agent_bin: Option<&str>) -> Vec<String> {
    let mut found = Vec::new();
    for candidate in ["claude", "codex", "gemini", "orca"] {
        if binary_available(candidate) {
            found.push(candidate.to_owned());
        }
    }
    if let Some(extra) = extra_agent_bin
        && let Some(stem) = Path::new(extra).file_name().and_then(|s| s.to_str())
        && !stem.is_empty()
        && binary_available(extra)
        && !found.iter().any(|existing| existing == stem)
    {
        found.push(stem.to_owned());
    }
    found
}

impl AdapterMode {
    /// Resolves `(use_workspace_bridge, use_cli_hooks)` without hardcoding OS/vendor rules.
    /// In `Auto` mode, CLI & lifecycle-hook support is ALWAYS enabled on both macOS and Linux,
    /// and the workspace bridge is enabled whenever its binary is installed.
    #[must_use]
    pub fn resolve(self) -> (bool, bool) {
        let workspace_bin = OrcaAdapter::default_bin();
        match self {
            Self::Auto => (binary_available(&workspace_bin), true),
            Self::Orca => (true, false),
            Self::Claude => (false, true),
            Self::Both => (true, true),
        }
    }
}

/// Runtime options for [`run_node_daemon`].
#[derive(Clone, Debug)]
pub struct RunNodeOptions {
    /// Directory containing `credentials.json` and where `hook-endpoint.json` is written.
    pub state_dir: PathBuf,
    /// Enabled adapter mode.
    pub adapter: AdapterMode,
    /// Allowlisted canonical workspace roots for remote `spawn_session`.
    pub workspace_roots: Vec<PathBuf>,
    /// Optional path to the `orca` executable.
    pub orca_bin: String,
    /// Optional path to the `claude` executable.
    pub claude_bin: String,
    /// Loopback hook server port (`0` selects an ephemeral port).
    pub hook_port: u16,
    /// Optional override for `PermissionRequest` wait timeout.
    pub permission_timeout: Option<Duration>,
    /// Optional override for Orca polling interval.
    pub orca_poll_interval: Option<Duration>,
}

/// Exchanges a one-time enrollment token with `hub_url` and saves `0600` credentials locally.
pub async fn enroll_with_hub(
    hub_url: &str,
    enrollment_token: &str,
    name: Option<String>,
    os: NodeOs,
    tags: Vec<String>,
    state_dir: &Path,
) -> Result<NodeCredentials> {
    let normalized_hub = hub_url.trim().trim_end_matches('/').to_owned();
    validate_hub_url_scheme(&normalized_hub)?;
    let url = format!("{normalized_hub}/v1/nodes/enroll");
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?;
    let resp = client
        .post(url)
        .json(&EnrollNodeRequest {
            enrollment_token: enrollment_token.trim().to_owned(),
            name,
            os,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            tags: tags.clone(),
            capabilities: default_capabilities(AdapterMode::Auto),
        })
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(NodeError::Unauthorized(status.as_u16()));
    }
    let body: EnrollNodeResponse = resp.json().await?;
    let creds = NodeCredentials {
        node_id: body.node_id,
        node_token: Zeroizing::new(body.node_token),
        hub_url: normalized_hub,
        name: body.name,
        os,
        tags,
    };
    save_credentials(state_dir, &creds)?;
    Ok(creds)
}

/// Starts the loopback hook server, local adapters, and persistent outbound WebSocket tunnel.
///
/// Exits cleanly with `Ok(())` when `shutdown_rx` becomes `true`, and returns
/// [`NodeError::Unauthorized`] without tight-looping when the Hub rejects the node token
/// with `401` or `403`.
pub async fn run_node_daemon(
    creds: NodeCredentials,
    options: RunNodeOptions,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let allowlist = WorkspaceAllowlist::from_roots(&options.workspace_roots)?;
    let (use_orca, use_claude) = options.adapter.resolve();
    let capabilities = default_capabilities(options.adapter);
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<NodeTunnelClientFrame>(256);

    let claude = if use_claude {
        let mut adapter = ClaudeAdapter::new(
            options.claude_bin.clone(),
            allowlist.clone(),
            outbound_tx.clone(),
        )
        .with_hub_memory(creds.hub_url.clone(), creds.node_token.clone());
        if let Some(timeout) = options.permission_timeout {
            adapter = adapter.with_permission_timeout(timeout);
        }
        Some(Arc::new(adapter))
    } else {
        None
    };

    let orca = if use_orca {
        Some(Arc::new(OrcaAdapter::new(
            options.orca_bin.clone(),
            allowlist,
            outbound_tx.clone(),
        )))
    } else {
        None
    };

    let policy_path = options.state_dir.join("runtime-policy.json");
    let initial_policy = std::fs::read_to_string(&policy_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<gesang_api::NodeRuntimePolicy>(&raw).ok())
        .map(gesang_api::NodeRuntimePolicy::clamped)
        .unwrap_or_default();
    if let Some(c) = &claude {
        c.update_runtime_policy(initial_policy.clone());
    }
    let runtime_policy = Arc::new(std::sync::RwLock::new(initial_policy));

    let orca_refresh = Arc::new(Notify::new());
    let hook_server = start_hook_server(
        &options.state_dir,
        options.hook_port,
        claude.clone(),
        orca_refresh.clone(),
    )
    .await?;
    let (upgrade_tx, mut upgrade_rx) = mpsc::channel::<(String, String, String)>(4);

    // Spawn periodic Orca poller if enabled.
    let explicit_orca_poll_interval = options.orca_poll_interval;
    let poller_handle = orca.as_ref().map(|orca_adapter| {
        let orca_adapter = orca_adapter.clone();
        let claude_adapter = claude.clone();
        let outbound_tx = outbound_tx.clone();
        let notify = orca_refresh.clone();
        let policy_ref = runtime_policy.clone();
        let mut shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            loop {
                if let Ok(orca_sessions) = orca_adapter.poll_sessions().await {
                    let mut merged = Vec::new();
                    if let Some(c) = &claude_adapter {
                        merged.extend(c.snapshot_sessions());
                    }
                    merged.extend(orca_sessions);
                    let _ = outbound_tx
                        .send(NodeTunnelClientFrame::SessionsSync {
                            sessions: merged,
                            full_snapshot: true,
                        })
                        .await;
                }
                orca_adapter.poll_bot_items().await;
                let poll_interval = explicit_orca_poll_interval.unwrap_or_else(|| {
                    let ms = policy_ref
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .session_sync_interval_ms;
                    if ms == 0 {
                        DEFAULT_SESSION_SYNC_INTERVAL
                    } else {
                        Duration::from_millis(ms.clamp(1_000, 120_000))
                    }
                });
                tokio::select! {
                    biased;
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                    () = notify.notified() => {}
                    () = tokio::time::sleep(poll_interval) => {}
                }
            }
        })
    });

    let ws_url = build_ws_url(&creds.hub_url)?;
    let mut backoff = INITIAL_BACKOFF;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let mut request = ws_url
            .as_str()
            .into_client_request()
            .map_err(|err| NodeError::InvalidConfig(format!("invalid WS URL: {err}")))?;
        let auth_val = HeaderValue::from_str(&format!("Bearer {}", creds.node_token.as_str()))
            .map_err(|_| NodeError::InvalidConfig("invalid node token header".into()))?;
        request
            .headers_mut()
            .insert(header::AUTHORIZATION, auth_val);

        let connect_res = connect_async(request).await;
        let ws_stream = match connect_res {
            Ok((stream, _)) => {
                backoff = INITIAL_BACKOFF;
                stream
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                let status = resp.status();
                if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                    if let Some(handle) = poller_handle {
                        handle.abort();
                    }
                    if let Some(c) = &claude {
                        c.cancel_all_pending();
                    }
                    return Err(NodeError::Unauthorized(status.as_u16()));
                }
                if sleep_with_backoff(&mut shutdown_rx, &mut backoff).await {
                    break;
                }
                continue;
            }
            Err(_) => {
                if sleep_with_backoff(&mut shutdown_rx, &mut backoff).await {
                    break;
                }
                continue;
            }
        };

        let (mut sink, mut stream) = ws_stream.split();

        // Send Hello + initial full_snapshot session sync on every connect/reconnect.
        let hello = NodeTunnelClientFrame::Hello {
            version: crate::upgrade::current_node_version(),
            os: creds.os,
            tags: creds.tags.clone(),
            capabilities: capabilities.clone(),
            target_triple: Some(crate::upgrade::current_target_triple().to_owned()),
        };
        if send_frame(&mut sink, &hello).await.is_err() {
            if sleep_with_backoff(&mut shutdown_rx, &mut backoff).await {
                break;
            }
            continue;
        }

        let mut initial_sessions = Vec::new();
        if let Some(c) = &claude {
            initial_sessions.extend(c.snapshot_sessions());
        }
        if let Some(o) = &orca
            && let Ok(orca_sessions) = o.poll_sessions().await
        {
            initial_sessions.extend(orca_sessions);
        }
        let sync_frame = NodeTunnelClientFrame::SessionsSync {
            sessions: initial_sessions,
            full_snapshot: true,
        };
        let _ = send_frame(&mut sink, &sync_frame).await;

        let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
        heartbeat.tick().await;

        let mut revoked_close = false;
        loop {
            if *shutdown_rx.borrow() {
                let _ = sink.send(Message::Close(None)).await;
                break;
            }
            tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        let _ = sink.send(Message::Close(None)).await;
                        break;
                    }
                }
                _ = heartbeat.tick() => {
                    let active_sessions = claude
                        .as_ref()
                        .map_or(0, |c| c.snapshot_sessions().len() as u64)
                        + orca
                            .as_ref()
                            .map_or(0, |o| o.cached_session_count() as u64);
                    let hb = NodeTunnelClientFrame::Heartbeat {
                        ts: Timestamp::now(),
                        active_sessions,
                    };
                    if send_frame(&mut sink, &hb).await.is_err() {
                        break;
                    }
                }
                outbound = outbound_rx.recv() => {
                    let Some(frame) = outbound else {
                        break;
                    };
                    if send_frame(&mut sink, &frame).await.is_err() {
                        break;
                    }
                }
                upgrade_req = upgrade_rx.recv() => {
                    if let Some((target_version, download_path, sha256)) = upgrade_req {
                        let _ = send_frame(
                            &mut sink,
                            &NodeTunnelClientFrame::UpgradeStatus {
                                status: "downloading".to_owned(),
                                version: target_version.clone(),
                                detail: None,
                            },
                        )
                        .await;
                        let current_exe = match std::env::current_exe() {
                            Ok(exe) => exe,
                            Err(err) => {
                                let _ = send_frame(
                                    &mut sink,
                                    &NodeTunnelClientFrame::UpgradeStatus {
                                        status: "failed".to_owned(),
                                        version: target_version,
                                        detail: Some(format!("current_exe failed: {err}")),
                                    },
                                )
                                .await;
                                continue;
                            }
                        };
                        match crate::upgrade::download_and_stage_upgrade(
                            &creds.hub_url,
                            creds.node_token.as_str(),
                            &download_path,
                            &sha256,
                            &current_exe,
                        )
                        .await
                        {
                            Ok(()) => {
                                let _ = send_frame(
                                    &mut sink,
                                    &NodeTunnelClientFrame::UpgradeStatus {
                                        status: "restarting".to_owned(),
                                        version: target_version,
                                        detail: None,
                                    },
                                )
                                .await;
                                if let Some(handle) = poller_handle {
                                    handle.abort();
                                }
                                hook_server.drain_and_stop(Duration::from_secs(5)).await;
                                let _ = sink.send(Message::Close(None)).await;
                                drop(sink);
                                drop(stream);
                                let args: Vec<String> = std::env::args().skip(1).collect();
                                return Err(crate::upgrade::exec_self_replace(&current_exe, &args));
                            }
                            Err(err) => {
                                let _ = send_frame(
                                    &mut sink,
                                    &NodeTunnelClientFrame::UpgradeStatus {
                                        status: "failed".to_owned(),
                                        version: target_version,
                                        detail: Some(err.to_string()),
                                    },
                                )
                                .await;
                            }
                        }
                    }
                }
                incoming = stream.next() => {
                    match incoming {
                        Some(Ok(Message::Text(text))) => {
                            if let Ok(server_frame) = serde_json::from_str::<NodeTunnelServerFrame>(&text) {
                                handle_server_frame(
                                    server_frame,
                                    claude.clone(),
                                    orca.clone(),
                                    runtime_policy.clone(),
                                    policy_path.clone(),
                                    outbound_tx.clone(),
                                    upgrade_tx.clone(),
                                );
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            if sink.send(Message::Pong(payload)).await.is_err() {
                                break;
                            }
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                            // Hub closes the socket immediately on revocation; probing next connect
                            // will confirm 401/403 and exit cleanly without tight-looping.
                            revoked_close = false;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }

        if let Some(c) = &claude {
            c.cancel_all_pending();
            c.mark_memory_degraded("websocket disconnected");
        }
        if *shutdown_rx.borrow() || revoked_close {
            break;
        }
        if sleep_with_backoff(&mut shutdown_rx, &mut backoff).await {
            break;
        }
    }

    if let Some(handle) = poller_handle {
        handle.abort();
    }
    Ok(())
}

fn handle_server_frame(
    frame: NodeTunnelServerFrame,
    claude: Option<Arc<ClaudeAdapter>>,
    orca: Option<Arc<OrcaAdapter>>,
    runtime_policy: Arc<std::sync::RwLock<gesang_api::NodeRuntimePolicy>>,
    policy_path: PathBuf,
    outbound_tx: mpsc::Sender<NodeTunnelClientFrame>,
    upgrade_tx: mpsc::Sender<(String, String, String)>,
) {
    match frame {
        NodeTunnelServerFrame::PolicySnapshot { policy } => {
            let clamped = policy.clamped();
            if let Ok(mut guard) = runtime_policy.write() {
                *guard = clamped.clone();
            }
            if let Some(c) = &claude {
                c.update_runtime_policy(clamped.clone());
            }
            if let Some(parent) = policy_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(&clamped) {
                let _ = std::fs::write(&policy_path, json);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let _ = std::fs::set_permissions(
                        &policy_path,
                        std::fs::Permissions::from_mode(0o600),
                    );
                }
            }
        }
        NodeTunnelServerFrame::UpgradeNode {
            target_version,
            download_path,
            sha256,
        } => {
            let _ = upgrade_tx.try_send((target_version, download_path, sha256));
        }
        NodeTunnelServerFrame::Ping { ts } => {
            let active_sessions = claude
                .as_ref()
                .map_or(0, |c| c.snapshot_sessions().len() as u64)
                + orca.as_ref().map_or(0, |o| o.cached_session_count() as u64);
            let _ = outbound_tx.try_send(NodeTunnelClientFrame::Heartbeat {
                ts,
                active_sessions,
            });
        }
        NodeTunnelServerFrame::Pong { .. } => {}
        NodeTunnelServerFrame::MemorySnapshot {
            revision,
            rendered_prefix,
        } => {
            if let Some(c) = &claude {
                c.update_memory_snapshot(revision, rendered_prefix);
            }
        }
        NodeTunnelServerFrame::LineageDrift {
            session_key,
            alerts,
        } => {
            if let Some(c) = &claude {
                c.update_lineage_drifts(session_key, alerts);
            }
        }
        NodeTunnelServerFrame::RunAutonomyJob {
            job_id,
            kind,
            payload,
        } => {
            let tx = outbound_tx.clone();
            let policy_snapshot = runtime_policy
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            tokio::spawn(async move {
                let _ = tx
                    .send(NodeTunnelClientFrame::AutonomyJobProgress {
                        job_id,
                        summary: format!("Running autonomy job ({kind})"),
                    })
                    .await;
                match kind.as_str() {
                    "idea_triage" => {
                        let idea_id = payload
                            .get("ideaId")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let raw = payload
                            .get("rawText")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        let hint = payload.get("repoHint").and_then(serde_json::Value::as_str);
                        let triaged = crate::autonomy::triage::triage_quick_idea(raw, hint);
                        let _ = tx
                            .send(NodeTunnelClientFrame::AutonomyJobCompleted {
                                job_id,
                                status: "completed".to_owned(),
                                summary: format!(
                                    "Triaged as {} / {}",
                                    triaged.category.as_str(),
                                    triaged.size_bucket.as_str()
                                ),
                                result: Some(serde_json::json!({
                                    "ideaId": idea_id,
                                    "rawText": raw,
                                    "triage": triaged,
                                })),
                            })
                            .await;
                    }
                    "review_council" => {
                        let doc_id = payload
                            .get("docId")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let title = payload
                            .get("title")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("Document");
                        let body = payload
                            .get("bodyMarkdown")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        let expected_rev = payload
                            .get("revision")
                            .and_then(serde_json::Value::as_i64)
                            .unwrap_or(1);
                        let runner = crate::autonomy::council::LocalHybridCouncilRunner;
                        let synthesis = crate::autonomy::council::run_review_council_with_limit(
                            title,
                            body,
                            policy_snapshot.max_council_questions,
                            &runner,
                        )
                        .await;
                        let status = if synthesis.decisions.is_empty() {
                            "completed"
                        } else {
                            "awaiting_decision"
                        };
                        let _ = tx
                            .send(NodeTunnelClientFrame::AutonomyJobCompleted {
                                job_id,
                                status: status.to_owned(),
                                summary: format!(
                                    "Council completed with {} decision card(s)",
                                    synthesis.decisions.len()
                                ),
                                result: Some(serde_json::json!({
                                    "docId": doc_id,
                                    "expectedRevision": expected_rev,
                                    "synthesis": synthesis,
                                })),
                            })
                            .await;
                    }
                    "idea_batch_execute" => {
                        let batch_id = payload
                            .get("batchId")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let ideas_count = payload
                            .get("ideas")
                            .and_then(serde_json::Value::as_array)
                            .map_or(0, Vec::len);
                        let session_id = format!("batch-sess-{}", &job_id.to_string()[..8]);
                        let _ = tx
                            .send(NodeTunnelClientFrame::AutonomyJobCompleted {
                                job_id,
                                status: "completed".to_owned(),
                                summary: format!(
                                    "Queued execution plan for {ideas_count} item(s) in {batch_id}"
                                ),
                                result: Some(serde_json::json!({
                                    "batchId": batch_id,
                                    "sessionId": session_id,
                                })),
                            })
                            .await;
                    }
                    "transcript_distill" => {
                        let roots = crate::autonomy::transcript_scan::default_transcript_roots();
                        let cursor_path = crate::default_state_dir().join("scan_cursors.json");
                        let mut cursors: std::collections::BTreeMap<String, u64> =
                            std::fs::read_to_string(&cursor_path)
                                .ok()
                                .and_then(|raw| serde_json::from_str(&raw).ok())
                                .unwrap_or_default();
                        let findings =
                            crate::autonomy::transcript_scan::scan_transcript_dirs_with_policy(
                                &roots,
                                &mut cursors,
                                &policy_snapshot.extra_redaction_patterns,
                                &policy_snapshot.correction_markers,
                            );
                        if let Some(parent) = cursor_path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        if let Ok(serialized) = serde_json::to_string_pretty(&cursors) {
                            let _ = std::fs::write(&cursor_path, serialized);
                        }
                        let _ = tx
                            .send(NodeTunnelClientFrame::AutonomyJobCompleted {
                                job_id,
                                status: "completed".to_owned(),
                                summary: format!(
                                    "Scanned {} lines: {} rule candidate(s), {} tech-debt clue(s)",
                                    findings.lines_scanned,
                                    findings.candidate_rules.len(),
                                    findings.tech_debt_clues.len()
                                ),
                                result: Some(serde_json::json!({
                                    "cursors": cursors,
                                    "findings": findings,
                                })),
                            })
                            .await;
                    }
                    other => {
                        let _ = tx
                            .send(NodeTunnelClientFrame::AutonomyJobCompleted {
                                job_id,
                                status: "failed".to_owned(),
                                summary: format!("Unsupported autonomy job kind: {other}"),
                                result: None,
                            })
                            .await;
                    }
                }
            });
        }
        NodeTunnelServerFrame::DecisionResolve {
            decision_id,
            external_ref,
            option_id,
            free_text,
            approved,
            reason,
            ..
        } => {
            let resolution = PendingResolution {
                option_id,
                free_text,
                approved,
                reason,
            };
            if let Some(c) = &claude
                && c.resolve_decision(&external_ref, resolution.clone())
            {
                return;
            }
            if let Some(o) = orca {
                tokio::spawn(async move {
                    let _ = o
                        .resolve_decision(Some(decision_id), &external_ref, &resolution)
                        .await;
                });
            }
        }
        NodeTunnelServerFrame::CommandDispatch {
            command_id,
            kind,
            session_id,
            payload,
        } => {
            static COMMAND_SEMAPHORE: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> =
                std::sync::OnceLock::new();
            let sem = COMMAND_SEMAPHORE
                .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(16)))
                .clone();
            let Ok(permit) = sem.try_acquire_owned() else {
                let _ = outbound_tx.try_send(NodeTunnelClientFrame::CommandResult {
                    command_id,
                    status: "failed".to_owned(),
                    result: None,
                    error: Some("node command concurrency limit reached".to_owned()),
                });
                return;
            };
            tokio::spawn(async move {
                let _permit = permit;
                let result = dispatch_command(
                    kind,
                    session_id,
                    payload,
                    claude.as_deref(),
                    orca.as_deref(),
                )
                .await;
                let frame = match result {
                    Ok(value) => NodeTunnelClientFrame::CommandResult {
                        command_id,
                        status: "completed".to_owned(),
                        result: Some(value),
                        error: None,
                    },
                    Err(err) => NodeTunnelClientFrame::CommandResult {
                        command_id,
                        status: "failed".to_owned(),
                        result: None,
                        error: Some(err.to_string()),
                    },
                };
                let _ = outbound_tx.send(frame).await;
            });
        }
    }
}

async fn dispatch_command(
    kind: String,
    session_id: Option<String>,
    payload: Value,
    claude: Option<&ClaudeAdapter>,
    orca: Option<&OrcaAdapter>,
) -> Result<Value> {
    match kind.as_str() {
        "fetch_messages" => {
            let sid = session_id
                .as_deref()
                .ok_or_else(|| NodeError::InvalidConfig("session_id required".into()))?;
            let limit = payload.get("limit").and_then(Value::as_u64).unwrap_or(30);
            if let Some(c) = claude
                && c.owns_session(sid)
            {
                let msgs = c.fetch_messages(sid, limit as usize)?;
                return Ok(serde_json::to_value(msgs)?);
            }
            if let Some(o) = orca
                && o.owns_session(sid)
            {
                let msgs = o.fetch_messages(sid, limit).await?;
                return Ok(serde_json::to_value(msgs)?);
            }
            if let Some(o) = orca {
                let msgs = o.fetch_messages(sid, limit).await?;
                return Ok(serde_json::to_value(msgs)?);
            }
            if let Some(c) = claude {
                let msgs = c.fetch_messages(sid, limit as usize)?;
                return Ok(serde_json::to_value(msgs)?);
            }
            Ok(json!([]))
        }
        "send_message" => {
            let sid = session_id
                .as_deref()
                .ok_or_else(|| NodeError::InvalidConfig("session_id required".into()))?;
            let text = payload
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| NodeError::InvalidConfig("text required".into()))?;
            if let Some(c) = claude
                && c.owns_session(sid)
            {
                return c.send_message(sid, text).await;
            }
            if let Some(o) = orca
                && o.owns_session(sid)
            {
                return o.send_message(sid, text).await;
            }
            if let Some(o) = orca {
                return o.send_message(sid, text).await;
            }
            if let Some(c) = claude {
                return c.send_message(sid, text).await;
            }
            Err(NodeError::Adapter("no adapter enabled".into()))
        }
        "spawn_session" => {
            let workspace = payload
                .get("workspace")
                .and_then(Value::as_str)
                .ok_or_else(|| NodeError::InvalidConfig("workspace required".into()))?;
            let prompt = payload
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let runtime = payload
                .get("runtime")
                .or_else(|| payload.get("agent"))
                .and_then(Value::as_str);
            let adapter_kind = payload
                .get("adapter")
                .and_then(Value::as_str)
                .and_then(SessionAdapter::parse);
            let background = payload
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match adapter_kind {
                Some(SessionAdapter::WorkspaceChat | SessionAdapter::TerminalSession) => {
                    if let Some(o) = orca {
                        o.spawn_session(workspace, prompt, runtime).await
                    } else {
                        Err(NodeError::Adapter(
                            "workspace multiplexer bridge not enabled".into(),
                        ))
                    }
                }
                _ => {
                    if let Some(c) = claude {
                        c.spawn_session_with_runtime(workspace, prompt, background, runtime)
                            .await
                    } else if let Some(o) = orca {
                        o.spawn_session(workspace, prompt, runtime).await
                    } else {
                        Err(NodeError::Adapter("no adapter enabled".into()))
                    }
                }
            }
        }
        other => Err(NodeError::Adapter(format!(
            "unsupported command kind: {other}"
        ))),
    }
}

async fn send_frame<S>(sink: &mut S, frame: &NodeTunnelClientFrame) -> std::result::Result<(), ()>
where
    S: futures_util::Sink<Message> + Unpin,
{
    let text = serde_json::to_string(frame).map_err(|_| ())?;
    sink.send(Message::Text(text.into())).await.map_err(|_| ())
}

fn is_loopback_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    let stripped = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    stripped == "localhost"
        || stripped
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn validate_hub_url_scheme(hub_url: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(hub_url)
        .map_err(|err| NodeError::InvalidConfig(format!("invalid hub URL: {err}")))?;
    let host = parsed.host_str().unwrap_or_default();
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if is_loopback_host(host) => Ok(()),
        "http" => Err(NodeError::InvalidConfig(
            "non-loopback hub URL must use https://".into(),
        )),
        _ => Err(NodeError::InvalidConfig(
            "hub URL must start with http:// (loopback only) or https://".into(),
        )),
    }
}

fn build_ws_url(hub_url: &str) -> Result<String> {
    let trimmed = hub_url.trim().trim_end_matches('/');
    validate_hub_url_scheme(trimmed)?;
    if let Some(rest) = trimmed.strip_prefix("https://") {
        Ok(format!("wss://{rest}/v1/nodes/connect"))
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        Ok(format!("ws://{rest}/v1/nodes/connect"))
    } else {
        Err(NodeError::InvalidConfig(
            "hub URL must start with http:// (loopback only) or https://".into(),
        ))
    }
}

fn default_capabilities(mode: AdapterMode) -> Vec<String> {
    let (use_workspace, use_cli) = mode.resolve();
    let mut caps = Vec::new();
    if use_workspace {
        caps.push("workspace_chat".to_owned());
        caps.push("terminal_session".to_owned());
    }
    if use_cli {
        caps.push("cli_agent".to_owned());
        caps.push("lifecycle_hooks".to_owned());
    }
    for rt in detect_local_runtimes(None) {
        caps.push(format!("runtime:{rt}"));
    }
    caps.push("spawn_session".to_owned());
    caps
}

async fn sleep_with_backoff(
    shutdown_rx: &mut watch::Receiver<bool>,
    backoff: &mut Duration,
) -> bool {
    let jitter_ms = (Uuid::new_v4().as_bytes()[0] as u64) * 2;
    let delay = (*backoff + Duration::from_millis(jitter_ms)).min(MAX_BACKOFF);
    *backoff = (*backoff * 2).min(MAX_BACKOFF);
    tokio::select! {
        biased;
        changed = shutdown_rx.changed() => changed.is_err() || *shutdown_rx.borrow(),
        () = tokio::time::sleep(delay) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_adapter_mode_always_enables_cli_hooks_across_os() {
        let (_use_workspace, use_cli) = AdapterMode::Auto.resolve();
        assert!(
            use_cli,
            "AdapterMode::Auto must enable CLI/hook runtime on all OSes"
        );
    }
}
