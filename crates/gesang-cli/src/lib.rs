//! Single-binary CLI and self-hosted server for `gesang`.

#![forbid(unsafe_code)]

pub mod config;
pub mod error;
pub mod remote;
pub mod server;

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use gesang_client::LearningAction;

use crate::{
    config::DriverKind,
    error::CliError,
    remote::{
        AttachOptions, ChatOptions, EvolveSettingsOptions, LoginOptions, LogsOptions, PsOptions,
        PullOptions, RemoteContext, RunOptions, ScheduleAddOptions, ScheduleAddSpec,
        WebhookAddOptions,
    },
    server::{DoctorOptions, InitOptions, ServeOptions},
};

/// Single-binary CLI and self-hosted control plane for `gesang`.
#[derive(Debug, Parser)]
#[command(
    name = "gesang",
    version,
    about = "Self-hosted personal cloud agent CLI and server"
)]
pub struct Cli {
    /// Named profile from `~/.config/gesang/config.toml` (or `GESANG_CONFIG`).
    #[arg(long, global = true)]
    pub profile: Option<String>,

    /// Path to client configuration file (overrides `GESANG_CONFIG`).
    #[arg(long, global = true)]
    pub client_config: Option<PathBuf>,

    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level `gesang` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Initialize local storage, keys, owner token, and `gesang.toml`.
    Init {
        /// Target data directory.
        #[arg(long, default_value = "./gesang-data")]
        data_dir: PathBuf,
        /// Runtime driver backend.
        #[arg(long, value_enum, default_value_t = DriverArg::Process)]
        driver: DriverArg,
        /// Node.js executable name or path (used when `--driver process`).
        #[arg(long)]
        node_bin: Option<String>,
        /// Path to the execution CLI entrypoint (`dist/bin.js`, used when `--driver process`).
        #[arg(long)]
        chopin_entry: Option<PathBuf>,
        /// Optional path to the encrypted SQLite native module (used when `--driver process`).
        #[arg(long)]
        native_module: Option<PathBuf>,
        /// Overwrite existing configuration and key files.
        #[arg(long)]
        force: bool,
    },
    /// Start the standalone HTTP, SSE, OpenAPI, and recovery server.
    Serve {
        /// Path to `gesang.toml`.
        #[arg(long, default_value = "./gesang-data/gesang.toml")]
        config: PathBuf,
        /// Socket bind address override (for example `127.0.0.1:8787`).
        #[arg(long)]
        bind: Option<String>,
        /// Built static web console directory (for example `apps/web/dist`).
        #[arg(long)]
        web_dir: Option<PathBuf>,
    },
    /// Issue single-use invite codes for built-in OAuth2 PKCE device login.
    Invite(InviteArgs),
    /// List and revoke authorized client devices.
    Device(DeviceArgs),
    /// Issue enrollment tokens, list, and revoke dynamic host nodes.
    Node(NodeArgs),
    /// Verify configuration, keys, database, runtime capabilities, and dependencies.
    Doctor {
        /// Path to `gesang.toml`.
        #[arg(long, default_value = "./gesang-data/gesang.toml")]
        config: PathBuf,
        /// Emit machine-readable JSON diagnostics.
        #[arg(long)]
        json: bool,
    },
    /// Download or read a verified binary and atomically replace this `gesang` executable.
    Upgrade {
        /// Local file path or HTTP(S) URL of the replacement `gesang` binary.
        #[arg(long)]
        bundle: String,
        /// Expected lowercase hex SHA-256 digest of the replacement binary.
        #[arg(long)]
        sha256: String,
    },
    /// Configure standalone owner authentication (Argon2id master password).
    Auth(AuthArgs),
    /// Authenticate against a `gesang` server and save a client profile.
    Login {
        /// Base URL of the `gesang` server.
        #[arg(long)]
        endpoint: String,
        /// Environment variable holding the bearer token.
        #[arg(long)]
        token_env: Option<String>,
        /// File path holding the bearer token.
        #[arg(long)]
        token_file: Option<PathBuf>,
        /// Permit plaintext `http://` for loopback development endpoints.
        #[arg(long)]
        allow_insecure_local: bool,
    },
    /// Submit a goal with an idempotent request ID and optionally stream progress.
    Run {
        /// Natural-language objective prompt.
        prompt: String,
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Model reference (`provider/model`).
        #[arg(long)]
        model: Option<String>,
        /// Attach to SSE events until the goal reaches a terminal state.
        #[arg(long)]
        wait: bool,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Interactive terminal chat session backed by OpenAPI and SSE.
    Chat {
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Existing goal identifier to continue chatting on.
        #[arg(long)]
        goal: Option<String>,
    },
    /// List goals and their execution phases.
    Ps {
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Maximum number of goals to return.
        #[arg(long, default_value_t = 20)]
        limit: u64,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Attach to an agent's SSE event stream (optionally scoped to a goal).
    Attach {
        /// Goal identifier to observe (all agent events when omitted).
        goal_id: Option<String>,
        /// Resume from a previously received SSE `Last-Event-ID`.
        #[arg(long)]
        last_event_id: Option<String>,
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Emit machine-readable JSON lines.
        #[arg(long)]
        json: bool,
    },
    /// Read the durable conversation transcript for a goal.
    Logs {
        /// Goal identifier to inspect.
        goal_id: String,
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// List or download and SHA-256-verify published goal artifacts.
    Pull {
        /// Goal identifier owning the artifacts.
        goal_id: String,
        /// Artifact identifier to download (lists artifacts when omitted).
        artifact_id: Option<String>,
        /// Destination directory for downloaded files.
        #[arg(long, default_value = ".")]
        out: PathBuf,
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Manage durable 7x24 cron and interval schedules.
    Schedule(ScheduleArgs),
    /// Manage HMAC-SHA256 pre-filtered webhook triggers.
    Webhook(WebhookArgs),
    /// Inspect and control recursive self-improvement (RSI).
    Evolve(EvolveArgs),
}

/// Arguments for `gesang invite`.
#[derive(Debug, Args)]
pub struct InviteArgs {
    /// Invite subcommand.
    #[command(subcommand)]
    pub command: InviteCommand,
}

/// Subcommands under `gesang invite`.
#[derive(Debug, Subcommand)]
pub enum InviteCommand {
    /// Issue a single-use, time-bounded invite/login code.
    Issue {
        /// Path to `gesang.toml`.
        #[arg(long, default_value = "./gesang-data/gesang.toml")]
        config: PathBuf,
        /// Owner subject bound to this invite (defaults to configured `auth.subject`).
        #[arg(long)]
        subject: Option<String>,
        /// Lifetime of the invite code in seconds.
        #[arg(long, default_value_t = 900)]
        ttl_secs: i64,
        /// OAuth scopes granted when redeemed.
        #[arg(long = "scope")]
        scopes: Vec<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

/// Arguments for `gesang device`.
#[derive(Debug, Args)]
pub struct DeviceArgs {
    /// Device subcommand.
    #[command(subcommand)]
    pub command: DeviceCommand,
}

/// Subcommands under `gesang device`.
#[derive(Debug, Subcommand)]
pub enum DeviceCommand {
    /// List authorized devices.
    List {
        /// Path to `gesang.toml`.
        #[arg(long, default_value = "./gesang-data/gesang.toml")]
        config: PathBuf,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Immediately revoke a device's access/refresh tokens and push registration.
    Revoke {
        /// Path to `gesang.toml`.
        #[arg(long, default_value = "./gesang-data/gesang.toml")]
        config: PathBuf,
        /// Device UUID to revoke.
        device_id: String,
    },
}

/// Arguments for `gesang node`.
#[derive(Debug, Args)]
pub struct NodeArgs {
    /// Node subcommand.
    #[command(subcommand)]
    pub command: NodeCommand,
}

/// Subcommands under `gesang node`.
#[derive(Debug, Subcommand)]
pub enum NodeCommand {
    /// Issue a single-use enrollment token for a new host node.
    Invite {
        /// Path to `gesang.toml`.
        #[arg(long, default_value = "./gesang-data/gesang.toml")]
        config: PathBuf,
        /// Suggested display name for the enrolling node.
        #[arg(long)]
        name: String,
        /// Optional grouping tags assigned to the node.
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Owner subject bound to this enrollment (defaults to configured `auth.subject`).
        #[arg(long)]
        subject: Option<String>,
        /// Lifetime of the enrollment token in seconds.
        #[arg(long, default_value_t = 900)]
        ttl_secs: i64,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// List enrolled non-revoked host nodes.
    List {
        /// Path to `gesang.toml`.
        #[arg(long, default_value = "./gesang-data/gesang.toml")]
        config: PathBuf,
        /// Owner subject whose nodes to list (defaults to configured `auth.subject`).
        #[arg(long)]
        subject: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Immediately revoke a host node and invalidate its token.
    Revoke {
        /// Path to `gesang.toml`.
        #[arg(long, default_value = "./gesang-data/gesang.toml")]
        config: PathBuf,
        /// Owner subject owning the node (defaults to configured `auth.subject`).
        #[arg(long)]
        subject: Option<String>,
        /// Node UUID to revoke.
        node_id: String,
    },
}

/// Runtime driver selection for `gesang init`.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum DriverArg {
    /// Direct single-host execution process driver.
    Process,
    /// Single-machine container or `bwrap` runtime driver.
    Local,
    /// Kubernetes REST API runtime driver.
    Kubernetes,
}

/// Arguments for `gesang schedule`.
#[derive(Debug, Args)]
pub struct ScheduleArgs {
    /// Schedule subcommand.
    #[command(subcommand)]
    pub command: ScheduleCommand,
}

/// Subcommands under `gesang schedule`.
#[derive(Debug, Subcommand)]
pub enum ScheduleCommand {
    /// List configured schedules.
    List {
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Create a new cron or interval schedule.
    Add {
        /// Unique schedule name.
        #[arg(long)]
        name: String,
        /// 5-field UTC cron expression.
        #[arg(long, conflicts_with = "every_ms")]
        cron: Option<String>,
        /// Fixed interval in milliseconds.
        #[arg(long, conflicts_with = "cron")]
        every_ms: Option<i64>,
        /// Prompt submitted on each fire.
        #[arg(long)]
        prompt: String,
        /// Create disabled.
        #[arg(long)]
        disabled: bool,
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Delete a schedule by ID.
    Rm {
        /// Schedule UUID.
        schedule_id: String,
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
    },
}

/// Arguments for `gesang webhook`.
#[derive(Debug, Args)]
pub struct WebhookArgs {
    /// Webhook subcommand.
    #[command(subcommand)]
    pub command: WebhookCommand,
}

/// Subcommands under `gesang webhook`.
#[derive(Debug, Subcommand)]
pub enum WebhookCommand {
    /// List configured webhook triggers.
    List {
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Create a new HMAC-SHA256 webhook trigger.
    Add {
        /// Unique webhook name.
        #[arg(long)]
        name: String,
        /// Environment variable holding the HMAC-SHA256 secret.
        #[arg(long, conflicts_with = "secret")]
        secret_env: Option<String>,
        /// Inline HMAC-SHA256 shared secret.
        #[arg(long, conflicts_with = "secret_env")]
        secret: Option<String>,
        /// Prompt submitted when a delivery passes signature and pre-filter checks.
        #[arg(long)]
        prompt: String,
        /// Required HTTP header (`KEY=VALUE`).
        #[arg(long = "header")]
        headers: Vec<String>,
        /// Required JSON field equality predicate (`PATH=VALUE`).
        #[arg(long)]
        json_eq: Vec<String>,
        /// Required JSON field existence predicate (`PATH`).
        #[arg(long)]
        json_exists: Vec<String>,
        /// Create disabled.
        #[arg(long)]
        disabled: bool,
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Delete a webhook trigger by ID.
    Rm {
        /// Webhook UUID.
        webhook_id: String,
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
    },
}

/// Arguments for `gesang evolve`.
#[derive(Debug, Args)]
pub struct EvolveArgs {
    /// RSI subcommand.
    #[command(subcommand)]
    pub command: EvolveCommand,
}

/// Subcommands under `gesang evolve`.
#[derive(Debug, Subcommand)]
pub enum EvolveCommand {
    /// Show RSI standing summary.
    Status {
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// List evaluated RSI changes.
    Changes {
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// List held RSI candidates awaiting review.
    Held {
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Approve evaluation of a held RSI candidate.
    Approve {
        /// Held candidate ID.
        id: String,
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
    },
    /// Reject a held RSI candidate.
    Reject {
        /// Held candidate ID.
        id: String,
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
    },
    /// Undo an adopted RSI change.
    Undo {
        /// Change ID.
        id: String,
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
    },
    /// Update RSI settings.
    Settings {
        /// Logical agent UUID override.
        #[arg(long)]
        agent: Option<String>,
        /// Weekly evaluation budget in USD.
        #[arg(long)]
        weekly_budget: Option<f64>,
        /// Clear the weekly evaluation budget.
        #[arg(long)]
        clear_budget: bool,
        /// Regular model reference.
        #[arg(long)]
        regular_model: Option<String>,
        /// Strong model reference.
        #[arg(long)]
        strong_model: Option<String>,
        /// Whether candidates require explicit owner review.
        #[arg(long)]
        hold_for_review: Option<bool>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

/// Executes a parsed [`Cli`] command.
pub async fn run(cli: Cli) -> Result<(), CliError> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let ctx = RemoteContext {
        config_path: cli.client_config,
        profile: cli.profile,
    };
    match cli.command {
        Command::Init {
            data_dir,
            driver,
            node_bin,
            chopin_entry,
            native_module,
            force,
        } => {
            let driver = match driver {
                DriverArg::Process => DriverKind::Process,
                DriverArg::Local => DriverKind::Local,
                DriverArg::Kubernetes => DriverKind::Kubernetes,
            };
            server::run_init(InitOptions {
                data_dir,
                driver,
                node_bin,
                chopin_entry,
                native_module,
                force,
            })
            .await
        }
        Command::Serve {
            config,
            bind,
            web_dir,
        } => {
            server::run_serve(ServeOptions {
                config,
                bind,
                web_dir,
            })
            .await
        }
        Command::Invite(args) => match args.command {
            InviteCommand::Issue {
                config,
                subject,
                ttl_secs,
                scopes,
                json,
            } => server::run_invite_issue(&config, subject, ttl_secs, scopes, json).await,
        },
        Command::Device(args) => match args.command {
            DeviceCommand::List { config, json } => server::run_device_list(&config, json).await,
            DeviceCommand::Revoke { config, device_id } => {
                server::run_device_revoke(&config, &device_id).await
            }
        },
        Command::Node(args) => match args.command {
            NodeCommand::Invite {
                config,
                name,
                tags,
                subject,
                ttl_secs,
                json,
            } => server::run_node_invite(&config, subject, &name, tags, ttl_secs, json).await,
            NodeCommand::List {
                config,
                subject,
                json,
            } => server::run_node_list(&config, subject, json).await,
            NodeCommand::Revoke {
                config,
                subject,
                node_id,
            } => server::run_node_revoke(&config, subject, &node_id).await,
        },
        Command::Doctor { config, json } => {
            server::run_doctor(DoctorOptions { config, json }).await
        }
        Command::Upgrade { bundle, sha256 } => run_cli_upgrade(&bundle, &sha256).await,
        Command::Auth(args) => match args.action {
            AuthAction::SetPassword {
                config,
                password_stdin,
            } => run_auth_set_password(&config, password_stdin).await,
        },
        Command::Login {
            endpoint,
            token_env,
            token_file,
            allow_insecure_local,
        } => {
            let profile_name = ctx.profile.clone().unwrap_or_else(|| "default".into());
            remote::run_login(
                &ctx,
                LoginOptions {
                    endpoint,
                    profile_name,
                    token_env,
                    token_file,
                    allow_insecure_local,
                },
            )
            .await
        }
        Command::Run {
            prompt,
            agent,
            model,
            wait,
            json,
        } => {
            remote::run_goal(
                &ctx,
                RunOptions {
                    prompt,
                    agent,
                    model,
                    wait,
                    json,
                },
            )
            .await
        }
        Command::Chat { agent, goal } => remote::run_chat(&ctx, ChatOptions { agent, goal }).await,
        Command::Ps { agent, limit, json } => {
            remote::run_ps(&ctx, PsOptions { agent, limit, json }).await
        }
        Command::Attach {
            goal_id,
            last_event_id,
            agent,
            json,
        } => {
            remote::run_attach(
                &ctx,
                AttachOptions {
                    goal_id,
                    last_event_id,
                    agent,
                    json,
                },
            )
            .await
        }
        Command::Logs {
            goal_id,
            agent,
            json,
        } => {
            remote::run_logs(
                &ctx,
                LogsOptions {
                    goal_id,
                    agent,
                    json,
                },
            )
            .await
        }
        Command::Pull {
            goal_id,
            artifact_id,
            out,
            agent,
            json,
        } => {
            remote::run_pull(
                &ctx,
                PullOptions {
                    goal_id,
                    artifact_id,
                    out_dir: out,
                    agent,
                    json,
                },
            )
            .await
        }
        Command::Schedule(args) => match args.command {
            ScheduleCommand::List { agent, json } => {
                remote::run_schedule_list(&ctx, agent, json).await
            }
            ScheduleCommand::Add {
                name,
                cron,
                every_ms,
                prompt,
                disabled,
                agent,
                json,
            } => {
                let spec = match (cron, every_ms) {
                    (Some(expr), None) => ScheduleAddSpec::Cron(expr),
                    (None, Some(ms)) => ScheduleAddSpec::EveryMs(ms),
                    _ => {
                        return Err(CliError::InvalidArgument(
                            "provide exactly one of --cron or --every-ms".into(),
                        ));
                    }
                };
                remote::run_schedule_add(
                    &ctx,
                    ScheduleAddOptions {
                        name,
                        spec,
                        prompt,
                        disabled,
                        agent,
                        json,
                    },
                )
                .await
            }
            ScheduleCommand::Rm { schedule_id, agent } => {
                remote::run_schedule_rm(&ctx, schedule_id, agent).await
            }
        },
        Command::Webhook(args) => match args.command {
            WebhookCommand::List { agent, json } => {
                remote::run_webhook_list(&ctx, agent, json).await
            }
            WebhookCommand::Add {
                name,
                secret_env,
                secret,
                prompt,
                headers,
                json_eq,
                json_exists,
                disabled,
                agent,
                json,
            } => {
                remote::run_webhook_add(
                    &ctx,
                    WebhookAddOptions {
                        name,
                        secret_env,
                        secret,
                        prompt,
                        headers,
                        json_eq,
                        json_exists,
                        disabled,
                        agent,
                        json,
                    },
                )
                .await
            }
            WebhookCommand::Rm { webhook_id, agent } => {
                remote::run_webhook_rm(&ctx, webhook_id, agent).await
            }
        },
        Command::Evolve(args) => match args.command {
            EvolveCommand::Status { agent, json } => {
                remote::run_evolve_status(&ctx, agent, json).await
            }
            EvolveCommand::Changes { agent, json } => {
                remote::run_evolve_changes(&ctx, agent, json).await
            }
            EvolveCommand::Held { agent, json } => remote::run_evolve_held(&ctx, agent, json).await,
            EvolveCommand::Approve { id, agent } => {
                remote::run_evolve_action(&ctx, agent, LearningAction::Approve { id }).await
            }
            EvolveCommand::Reject { id, agent } => {
                remote::run_evolve_action(&ctx, agent, LearningAction::Reject { id }).await
            }
            EvolveCommand::Undo { id, agent } => {
                remote::run_evolve_action(&ctx, agent, LearningAction::Undo { id }).await
            }
            EvolveCommand::Settings {
                agent,
                weekly_budget,
                clear_budget,
                regular_model,
                strong_model,
                hold_for_review,
                json,
            } => {
                remote::run_evolve_settings(
                    &ctx,
                    EvolveSettingsOptions {
                        agent,
                        weekly_budget,
                        clear_budget,
                        regular_model,
                        strong_model,
                        hold_for_review,
                        json,
                    },
                )
                .await
            }
        },
    }
}

async fn run_cli_upgrade(bundle: &str, sha256: &str) -> Result<(), CliError> {
    use std::{fmt::Write as _, io::Write as _};

    use sha2::Digest as _;

    let bytes = if bundle.starts_with("http://") || bundle.starts_with("https://") {
        let resp = reqwest::get(bundle).await.map_err(|err| CliError::Io {
            path: PathBuf::from(bundle),
            source: std::io::Error::other(err.to_string()),
        })?;
        if !resp.status().is_success() {
            return Err(CliError::Io {
                path: PathBuf::from(bundle),
                source: std::io::Error::other(format!("download returned HTTP {}", resp.status())),
            });
        }
        resp.bytes()
            .await
            .map_err(|err| CliError::Io {
                path: PathBuf::from(bundle),
                source: std::io::Error::other(err.to_string()),
            })?
            .to_vec()
    } else {
        std::fs::read(bundle).map_err(|source| CliError::Io {
            path: PathBuf::from(bundle),
            source,
        })?
    };

    let digest = sha2::Sha256::digest(&bytes);
    let mut actual_hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(actual_hex, "{b:02x}");
    }
    let expected = sha256.trim().to_ascii_lowercase();
    if actual_hex != expected {
        return Err(CliError::Io {
            path: PathBuf::from(bundle),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("SHA-256 mismatch: expected {expected}, got {actual_hex}"),
            ),
        });
    }

    let current_exe = std::env::current_exe().map_err(|source| CliError::Io {
        path: PathBuf::from("current_exe"),
        source,
    })?;
    let exe_dir = current_exe.parent().ok_or_else(|| CliError::Io {
        path: current_exe.clone(),
        source: std::io::Error::other("executable has no parent directory"),
    })?;
    let staged = exe_dir.join(format!(".gesang.stage.{}", std::process::id()));
    let mut out = std::fs::File::create(&staged).map_err(|source| CliError::Io {
        path: staged.clone(),
        source,
    })?;
    out.write_all(&bytes).map_err(|source| CliError::Io {
        path: staged.clone(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = out
            .metadata()
            .map_err(|source| CliError::Io {
                path: staged.clone(),
                source,
            })?
            .permissions();
        perms.set_mode(0o755);
        out.set_permissions(perms).map_err(|source| CliError::Io {
            path: staged.clone(),
            source,
        })?;
    }
    out.sync_all().map_err(|source| CliError::Io {
        path: staged.clone(),
        source,
    })?;
    drop(out);
    std::fs::rename(&staged, &current_exe).map_err(|source| CliError::Io {
        path: current_exe.clone(),
        source,
    })?;
    println!(
        "Upgraded {} (sha256={actual_hex}). Restart the server to activate.",
        current_exe.display()
    );
    Ok(())
}

/// Arguments for `gesang auth` subcommands.
#[derive(Debug, Args)]
pub struct AuthArgs {
    /// Auth action to execute.
    #[command(subcommand)]
    pub action: AuthAction,
}

/// Supported `gesang auth` actions.
#[derive(Debug, Subcommand)]
pub enum AuthAction {
    /// Set or rotate the standalone Argon2id master password.
    SetPassword {
        /// Path to `gesang.toml`.
        #[arg(long, default_value = "./gesang-data/gesang.toml")]
        config: PathBuf,
        /// Read the plaintext master password from standard input.
        #[arg(long)]
        password_stdin: bool,
    },
}

async fn run_auth_set_password(
    config_path: &std::path::Path,
    password_stdin: bool,
) -> Result<(), CliError> {
    use std::io::Read as _;

    if !password_stdin {
        return Err(CliError::Io {
            path: config_path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "pass --password-stdin to supply the master password safely",
            ),
        });
    }
    let mut password = String::new();
    std::io::stdin()
        .read_to_string(&mut password)
        .map_err(|source| CliError::Io {
            path: PathBuf::from("stdin"),
            source,
        })?;
    let trimmed = password.trim();
    let cfg = config::load_server_config(config_path)?;
    let key_bytes =
        std::fs::read(&cfg.storage.payload_key_file).map_err(|source| CliError::Io {
            path: cfg.storage.payload_key_file.clone(),
            source,
        })?;
    let key_arr: [u8; 32] = key_bytes.try_into().map_err(|_| CliError::Io {
        path: cfg.storage.payload_key_file.clone(),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "payload key must be 32 bytes",
        ),
    })?;
    let store = gesang_core::Store::open_sqlite(
        &cfg.storage.sqlite_path,
        gesang_core::PayloadKey::new(key_arr),
    )
    .await?;
    let owner = store.primary_owner().await?.ok_or_else(|| CliError::Io {
        path: cfg.storage.sqlite_path.clone(),
        source: std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no owner found; run `gesang init` first",
        ),
    })?;
    let hash = gesang_core::hash_master_password(trimmed)?;
    store.set_master_password(owner.id, &hash).await?;
    println!("Updated Argon2id master password for owner {}", owner.id);
    Ok(())
}
