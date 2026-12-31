//! Single-binary CLI for the `gesang-node` outbound connector.

#![forbid(unsafe_code)]

use std::{io::Read as _, path::PathBuf};

use clap::{Parser, Subcommand, ValueEnum};
use gesang_api::NodeOs;
use gesang_node::{
    AdapterMode, OrcaAdapter, RunNodeOptions, ServicePlatform, default_state_dir, enroll_with_hub,
    generate_launchd_plist, generate_systemd_unit, install_claude_hooks, install_service_file,
    load_credentials, run_cli_upgrade, run_doctor, run_hook_client, run_node_daemon,
};
use tokio::sync::watch;

#[derive(Debug, Parser)]
#[command(
    name = "gesang-node",
    version,
    about = "Outbound multi-host node connector for gesang"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Exchange a one-time enrollment token for per-node credentials.
    Enroll {
        /// Base HTTP/HTTPS URL of the `gesang` hub.
        #[arg(long)]
        hub: String,
        /// One-time enrollment token issued by the hub.
        #[arg(long, conflicts_with = "token_file")]
        token: Option<String>,
        /// Path to a file containing the one-time enrollment token.
        #[arg(long, conflicts_with = "token")]
        token_file: Option<PathBuf>,
        /// Optional node display name override.
        #[arg(long)]
        name: Option<String>,
        /// Host operating system.
        #[arg(long, value_enum)]
        os: Option<OsArg>,
        /// Grouping tags applied to this node.
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Directory where `credentials.json` is stored (`0600`).
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Run the outbound WebSocket tunnel and local loopback hook server.
    Run {
        /// Directory containing `credentials.json`.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Adapter mode to enable.
        #[arg(long, value_enum, default_value_t = AdapterArg::Auto)]
        adapter: AdapterArg,
        /// Allowlisted root directories for remote `spawn_session`.
        #[arg(long = "workspace-root")]
        workspace_roots: Vec<PathBuf>,
        /// Path to the optional workspace multiplexer executable.
        #[arg(long, alias = "orca-bin")]
        workspace_bin: Option<String>,
        /// Path to the default CLI agent executable.
        #[arg(long, alias = "claude-bin", default_value = "claude")]
        agent_bin: String,
        /// Loopback port for the local hook server (`0` uses an ephemeral port).
        #[arg(long, default_value_t = 0)]
        hook_port: u16,
    },
    /// Forward a lifecycle hook stdin payload to the local loopback hook server.
    Hook {
        /// Hook event slug (`session-start`, `pre-tool-use`, `permission-request`, etc.).
        event: String,
        /// Directory containing `hook-endpoint.json`.
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Install or print lifecycle hook integrations for coding agent CLIs.
    Hooks {
        #[command(subcommand)]
        action: HooksCommand,
    },
    /// Legacy alias for `gesang-node hooks install --target claude-code`.
    #[command(hide = true)]
    InstallClaudeHooks {
        /// Directory containing `hook-endpoint.json`.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Path to Claude Code `settings.json`.
        #[arg(long)]
        settings: Option<PathBuf>,
        /// Print merged JSON without modifying the file.
        #[arg(long)]
        dry_run: bool,
    },
    /// Generate or install a background user service unit (`systemd` or `launchd`).
    Service {
        #[command(subcommand)]
        action: ServiceCommand,
    },
    /// Download, verify SHA-256, and atomically upgrade `gesang-node` (and `gesang-mcp`).
    Upgrade {
        /// Directory containing `credentials.json`.
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Print diagnostic health checks for credentials, Hub connectivity, and local CLIs.
    Doctor {
        /// Directory containing `credentials.json`.
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Incrementally scan local agent transcripts with secret redaction and print findings summary.
    DistillSessions {
        /// Directory containing `scan_cursors.json`.
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum HooksCommand {
    /// Install or print lifecycle hook wiring for a supported agent CLI target.
    Install {
        /// Target agent runtime (`claude-code`, `gemini`, `codex`, or `generic`).
        #[arg(long, value_enum, default_value_t = HookTargetArg::ClaudeCode)]
        target: HookTargetArg,
        /// Directory containing `hook-endpoint.json`.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Path to target settings JSON file (defaults to standard per-user path).
        #[arg(long)]
        settings: Option<PathBuf>,
        /// Print generated JSON without modifying files.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum HookTargetArg {
    ClaudeCode,
    Gemini,
    Codex,
    Generic,
}

#[derive(Debug, Subcommand)]
enum ServiceCommand {
    /// Generate a `systemd --user` unit (Linux) or `launchd` plist (macOS).
    Generate {
        /// Target platform (`macos` or `linux`).
        #[arg(long, value_enum)]
        platform: Option<OsArg>,
        /// Directory containing `credentials.json`.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Adapter mode to enable.
        #[arg(long, value_enum, default_value_t = AdapterArg::Auto)]
        adapter: AdapterArg,
        /// Allowlisted root directories for remote `spawn_session`.
        #[arg(long = "workspace-root")]
        workspace_roots: Vec<PathBuf>,
        /// Write the generated file to the standard per-user service directory.
        #[arg(long)]
        install: bool,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum OsArg {
    Macos,
    Linux,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum AdapterArg {
    Auto,
    #[value(alias = "orca")]
    Workspace,
    #[value(alias = "claude")]
    Cli,
    #[value(alias = "both")]
    All,
}

#[tokio::main]
async fn main() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();
    if let Err(err) = dispatch(cli).await {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = sigterm.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn dispatch(cli: Cli) -> gesang_node::Result<()> {
    match cli.command {
        Command::Enroll {
            hub,
            token,
            token_file,
            name,
            os,
            tags,
            state_dir,
        } => {
            let resolved_token = match (token, token_file) {
                (Some(t), None) => t,
                (None, Some(path)) => std::fs::read_to_string(&path)
                    .map_err(|source| gesang_node::NodeError::Io { path, source })?
                    .trim()
                    .to_owned(),
                _ => {
                    return Err(gesang_node::NodeError::InvalidConfig(
                        "exactly one of --token or --token-file is required".into(),
                    ));
                }
            };
            let dir = state_dir.unwrap_or_else(default_state_dir);
            let resolved_os = match os {
                Some(OsArg::Macos) => NodeOs::Macos,
                Some(OsArg::Linux) => NodeOs::Linux,
                None if cfg!(target_os = "macos") => NodeOs::Macos,
                None => NodeOs::Linux,
            };
            let creds =
                enroll_with_hub(&hub, &resolved_token, name, resolved_os, tags, &dir).await?;
            println!(
                "Enrolled node {} ({}) in {}",
                creds.name,
                creds.node_id,
                dir.display()
            );
            Ok(())
        }
        Command::Run {
            state_dir,
            adapter,
            workspace_roots,
            workspace_bin,
            agent_bin,
            hook_port,
        } => {
            let dir = state_dir.unwrap_or_else(default_state_dir);
            let creds = load_credentials(&dir)?;
            let adapter_mode = match adapter {
                AdapterArg::Auto => AdapterMode::Auto,
                AdapterArg::Workspace => AdapterMode::Orca,
                AdapterArg::Cli => AdapterMode::Claude,
                AdapterArg::All => AdapterMode::Both,
            };
            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            tokio::spawn(async move {
                wait_for_shutdown_signal().await;
                let _ = shutdown_tx.send(true);
            });
            run_node_daemon(
                creds,
                RunNodeOptions {
                    state_dir: dir,
                    adapter: adapter_mode,
                    workspace_roots,
                    orca_bin: workspace_bin.unwrap_or_else(OrcaAdapter::default_bin),
                    claude_bin: agent_bin,
                    hook_port,
                    permission_timeout: None,
                    orca_poll_interval: None,
                },
                shutdown_rx,
            )
            .await
        }
        Command::Hook { event, state_dir } => {
            const MAX_HOOK_STDIN_BYTES: usize = 2 * 1024 * 1024;
            let dir = state_dir.unwrap_or_else(default_state_dir);
            let mut buf = Vec::new();
            let _ = std::io::stdin()
                .take((MAX_HOOK_STDIN_BYTES + 1) as u64)
                .read_to_end(&mut buf);
            if buf.len() > MAX_HOOK_STDIN_BYTES {
                println!("{{}}");
                return Ok(());
            }
            let out = run_hook_client(&dir, &event, &buf).await;
            println!("{out}");
            Ok(())
        }
        Command::Hooks { action } => match action {
            HooksCommand::Install {
                target,
                state_dir,
                settings,
                dry_run,
            } => {
                let dir = state_dir.unwrap_or_else(default_state_dir);
                match target {
                    HookTargetArg::ClaudeCode => {
                        let settings_path = settings.unwrap_or_else(|| {
                            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_owned());
                            PathBuf::from(home).join(".claude/settings.json")
                        });
                        let merged = install_claude_hooks(&dir, &settings_path, dry_run)?;
                        if dry_run {
                            println!("{}", serde_json::to_string_pretty(&merged)?);
                        } else {
                            println!("Updated Claude Code hooks in {}", settings_path.display());
                        }
                        Ok(())
                    }
                    HookTargetArg::Gemini => {
                        let exe = std::env::current_exe()
                            .unwrap_or_else(|_| PathBuf::from("gesang-node"));
                        let payload = serde_json::json!({
                            "hooks": {
                                "SessionStart": [{ "command": format!("{} hook session-start --state-dir {}", exe.display(), dir.display()) }],
                                "BeforeTool": [{ "command": format!("{} hook pre-tool-use --state-dir {}", exe.display(), dir.display()) }],
                                "AfterAgent": [{ "command": format!("{} hook stop --state-dir {}", exe.display(), dir.display()) }]
                            }
                        });
                        println!("{}", serde_json::to_string_pretty(&payload)?);
                        Ok(())
                    }
                    HookTargetArg::Codex | HookTargetArg::Generic => {
                        let exe = std::env::current_exe()
                            .unwrap_or_else(|_| PathBuf::from("gesang-node"));
                        let payload = serde_json::json!({
                            "hookEndpointStateDir": dir.display().to_string(),
                            "hookCommandTemplate": format!("{} hook <event> --state-dir {}", exe.display(), dir.display()),
                            "events": ["session-start", "pre-tool-use", "permission-request", "post-tool-use", "stop", "session-end"],
                            "mcpStdio": {
                                "command": "gesang-mcp",
                                "args": ["--state-dir", dir.display().to_string()]
                            }
                        });
                        println!("{}", serde_json::to_string_pretty(&payload)?);
                        Ok(())
                    }
                }
            }
        },
        Command::InstallClaudeHooks {
            state_dir,
            settings,
            dry_run,
        } => {
            let dir = state_dir.unwrap_or_else(default_state_dir);
            let settings_path = settings.unwrap_or_else(|| {
                let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_owned());
                PathBuf::from(home).join(".claude/settings.json")
            });
            let merged = install_claude_hooks(&dir, &settings_path, dry_run)?;
            if dry_run {
                println!("{}", serde_json::to_string_pretty(&merged)?);
            } else {
                println!("Updated Claude hooks in {}", settings_path.display());
            }
            Ok(())
        }
        Command::Service { action } => match action {
            ServiceCommand::Generate {
                platform,
                state_dir,
                adapter,
                workspace_roots,
                install,
            } => {
                let target_platform = match platform {
                    Some(OsArg::Macos) => ServicePlatform::Macos,
                    Some(OsArg::Linux) => ServicePlatform::Linux,
                    None => ServicePlatform::host_default(),
                };
                let dir = state_dir.unwrap_or_else(default_state_dir);
                let adapter_str = match adapter {
                    AdapterArg::Auto => "auto",
                    AdapterArg::Workspace => "workspace",
                    AdapterArg::Cli => "cli",
                    AdapterArg::All => "all",
                };
                let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("gesang-node"));
                let content = match target_platform {
                    ServicePlatform::Linux => {
                        generate_systemd_unit(&exe, &dir, adapter_str, &workspace_roots)?
                    }
                    ServicePlatform::Macos => {
                        generate_launchd_plist(&exe, &dir, adapter_str, &workspace_roots)?
                    }
                };
                if install {
                    let path = install_service_file(target_platform, &content)?;
                    println!("Installed service file at {}", path.display());
                } else {
                    print!("{content}");
                }
                Ok(())
            }
        },
        Command::Upgrade { state_dir } => {
            let dir = state_dir.unwrap_or_else(default_state_dir);
            let version = run_cli_upgrade(&dir).await?;
            println!("Upgraded gesang-node to version {version}");
            Ok(())
        }
        Command::Doctor { state_dir } => {
            let dir = state_dir.unwrap_or_else(default_state_dir);
            run_doctor(&dir).await
        }
        Command::DistillSessions { state_dir } => {
            let dir = state_dir.unwrap_or_else(default_state_dir);
            let roots = gesang_node::autonomy::transcript_scan::default_transcript_roots();
            let cursor_path = dir.join("scan_cursors.json");
            let mut cursors: std::collections::BTreeMap<String, u64> =
                std::fs::read_to_string(&cursor_path)
                    .ok()
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_default();
            let findings =
                gesang_node::autonomy::transcript_scan::scan_transcript_dirs(&roots, &mut cursors);
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(serialized) = serde_json::to_string_pretty(&cursors) {
                let _ = std::fs::write(&cursor_path, serialized);
            }
            println!(
                "Scanned {} line(s): {} candidate rule(s), {} tech-debt clue(s).",
                findings.lines_scanned,
                findings.candidate_rules.len(),
                findings.tech_debt_clues.len()
            );
            Ok(())
        }
    }
}
