//! Remote CLI commands backed by `gesang-client` OpenAPI 3.1 + SSE contracts.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use gesang_api::{
    AgentEvent, AgentEventKind, CommandAuthorization, ConversationState, GoalArtifactsResponse,
    GoalCommand, GoalGrant, JsonFieldRule, JsonMatchCondition, PublishedArtifact,
    ScheduleDefinition, ScheduleSpec, WebhookFilter, WebhookTriggerDefinition,
};
use gesang_client::{
    Client, GrantView, LearningAction, LearningSettingsChange, NumberChange, Permission, TextChange,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use zeroize::Zeroizing;

use crate::{
    config::{
        DEFAULT_TOKEN_ENV, ProfileConfig, is_loopback_http, load_client_config,
        resolve_client_config_path, resolve_token, save_client_config,
    },
    error::CliError,
};

/// Shared profile and config overrides for remote commands.
#[derive(Clone, Debug, Default)]
pub struct RemoteContext {
    /// Explicit path to client `config.toml`.
    pub config_path: Option<PathBuf>,
    /// Named profile override.
    pub profile: Option<String>,
}

/// Options for `gesang login`.
#[derive(Clone, Debug)]
pub struct LoginOptions {
    /// Base URL of the `gesang` server.
    pub endpoint: String,
    /// Profile name to create or update.
    pub profile_name: String,
    /// Environment variable holding the bearer token.
    pub token_env: Option<String>,
    /// File path holding the bearer token.
    pub token_file: Option<PathBuf>,
    /// Permit plaintext `http://` for loopback addresses.
    pub allow_insecure_local: bool,
}

/// Options for `gesang run`.
#[derive(Clone, Debug)]
pub struct RunOptions {
    /// Natural-language objective prompt.
    pub prompt: String,
    /// Optional agent UUID override.
    pub agent: Option<String>,
    /// Optional model identifier (`provider/model`).
    pub model: Option<String>,
    /// Attach to SSE events until the goal reaches a terminal state.
    pub wait: bool,
    /// Emit machine-readable JSON output.
    pub json: bool,
}

/// Options for `gesang chat`.
#[derive(Clone, Debug)]
pub struct ChatOptions {
    /// Optional agent UUID override.
    pub agent: Option<String>,
    /// Optional existing goal ID to continue chatting on.
    pub goal: Option<String>,
}

/// Options for `gesang ps`.
#[derive(Clone, Debug)]
pub struct PsOptions {
    /// Optional agent UUID override.
    pub agent: Option<String>,
    /// Maximum number of goals to list.
    pub limit: u64,
    /// Emit machine-readable JSON output.
    pub json: bool,
}

/// Options for `gesang attach`.
#[derive(Clone, Debug)]
pub struct AttachOptions {
    /// Optional goal identifier to observe (subscribes to all agent events when omitted).
    pub goal_id: Option<String>,
    /// Optional SSE `Last-Event-ID` cursor to resume from (`<bootId>:<seq>` or numeric).
    pub last_event_id: Option<String>,
    /// Optional agent UUID override.
    pub agent: Option<String>,
    /// Emit machine-readable JSON lines.
    pub json: bool,
}

/// Options for `gesang logs`.
#[derive(Clone, Debug)]
pub struct LogsOptions {
    /// Goal identifier whose conversation transcript is read.
    pub goal_id: String,
    /// Optional agent UUID override.
    pub agent: Option<String>,
    /// Emit machine-readable JSON output.
    pub json: bool,
}

/// Options for `gesang pull`.
#[derive(Clone, Debug)]
pub struct PullOptions {
    /// Goal identifier owning the artifacts.
    pub goal_id: String,
    /// Optional artifact identifier (lists artifacts when omitted).
    pub artifact_id: Option<String>,
    /// Destination directory for downloaded artifacts.
    pub out_dir: PathBuf,
    /// Optional agent UUID override.
    pub agent: Option<String>,
    /// Emit machine-readable JSON output.
    pub json: bool,
}

/// Schedule specification variant for `gesang schedule add`.
#[derive(Clone, Debug)]
pub enum ScheduleAddSpec {
    /// Standard 5-field UTC cron expression.
    Cron(String),
    /// Fixed interval in milliseconds.
    EveryMs(i64),
}

/// Options for `gesang schedule add`.
#[derive(Clone, Debug)]
pub struct ScheduleAddOptions {
    /// Unique schedule name within the agent scope.
    pub name: String,
    /// Recurrence specification.
    pub spec: ScheduleAddSpec,
    /// Prompt submitted on each schedule fire.
    pub prompt: String,
    /// Create the schedule disabled.
    pub disabled: bool,
    /// Optional agent UUID override.
    pub agent: Option<String>,
    /// Emit machine-readable JSON output.
    pub json: bool,
}

/// Options for `gesang webhook add`.
#[derive(Clone, Debug)]
pub struct WebhookAddOptions {
    /// Unique webhook name within the agent scope.
    pub name: String,
    /// Environment variable holding the HMAC-SHA256 shared secret.
    pub secret_env: Option<String>,
    /// Inline HMAC-SHA256 shared secret.
    pub secret: Option<String>,
    /// Prompt submitted when a webhook delivery matches.
    pub prompt: String,
    /// Required HTTP headers (`KEY=VALUE`).
    pub headers: Vec<String>,
    /// Required JSON field equality rules (`PATH=VALUE`).
    pub json_eq: Vec<String>,
    /// Required JSON field existence rules (`PATH`).
    pub json_exists: Vec<String>,
    /// Create the webhook disabled.
    pub disabled: bool,
    /// Optional agent UUID override.
    pub agent: Option<String>,
    /// Emit machine-readable JSON output.
    pub json: bool,
}

/// Options for `gesang evolve settings`.
#[derive(Clone, Debug)]
pub struct EvolveSettingsOptions {
    /// Optional agent UUID override.
    pub agent: Option<String>,
    /// New weekly budget in USD.
    pub weekly_budget: Option<f64>,
    /// Clear the weekly budget.
    pub clear_budget: bool,
    /// New regular model reference.
    pub regular_model: Option<String>,
    /// New strong model reference.
    pub strong_model: Option<String>,
    /// Require explicit owner approval before evaluating held candidates.
    pub hold_for_review: Option<bool>,
    /// Emit machine-readable JSON output.
    pub json: bool,
}

struct ResolvedClient {
    client: Arc<Client>,
    profile: ProfileConfig,
    token: Zeroizing<String>,
}

/// Authenticates against `/.well-known/gesang-configuration` and `/v1/self` and saves a profile.
pub async fn run_login(ctx: &RemoteContext, options: LoginOptions) -> Result<(), CliError> {
    let config_path = resolve_client_config_path(ctx.config_path.as_deref())?;
    let allow_insecure = options.allow_insecure_local || is_loopback_http(&options.endpoint);
    let token = resolve_token(options.token_env.as_deref(), options.token_file.as_deref())?;
    let client = Client::new(
        options.endpoint.clone(),
        Some(token.as_str().to_owned()),
        allow_insecure,
    )?;

    let server_cfg = client.configuration().await?;
    let session = client.session().await?;

    let mut config = load_client_config(&config_path)?;
    let profile = ProfileConfig {
        endpoint: options.endpoint,
        agent_id: session.agent_id.clone(),
        token_env: if options.token_file.is_some() {
            options.token_env
        } else {
            Some(
                options
                    .token_env
                    .unwrap_or_else(|| DEFAULT_TOKEN_ENV.into()),
            )
        },
        token_file: options.token_file,
        allow_insecure_local: allow_insecure,
    };
    config
        .profiles
        .insert(options.profile_name.clone(), profile);
    config.default_profile = Some(options.profile_name.clone());
    save_client_config(&config_path, &config)?;

    println!("Logged in to profile `{}`", options.profile_name);
    println!(
        "  endpoint:    {}",
        config.profiles[&options.profile_name].endpoint
    );
    println!("  issuer:      {}", server_cfg.issuer);
    println!("  api_version: {}", server_cfg.api_version);
    println!("  agent_id:    {}", session.agent_id);
    println!("  config:      {}", config_path.display());
    Ok(())
}

/// Submits a goal with an idempotent UUIDv4 `requestId` and optionally waits on SSE events.
pub async fn run_goal(ctx: &RemoteContext, options: RunOptions) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = options
        .agent
        .unwrap_or_else(|| resolved.profile.agent_id.clone());

    if let Some(model) = options.model.as_deref()
        && let Ok(choices) = resolved.client.models(&agent_id).await
    {
        let valid = choices.models.iter().any(|choice| {
            let qualified = format!("{}/{}", choice.provider, choice.model_id);
            choice.model_id == model || qualified == model
        });
        if !valid {
            return Err(CliError::InvalidArgument(format!(
                "model `{model}` is not in the agent's available model catalog"
            )));
        }
    }

    let grant = ensure_active_grant(&resolved.client, &agent_id).await?;
    let pending =
        resolved
            .client
            .prepare_goal(agent_id.clone(), grant, options.prompt, Vec::new())?;
    let receipt = resolved.client.submit(pending).await?;
    let goal_id = receipt.goal_id.clone();

    if options.json && !options.wait {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct RunOutput<'a> {
            request_id: &'a str,
            agent_id: &'a str,
            state: &'a str,
            goal_id: Option<&'a str>,
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&RunOutput {
                request_id: &receipt.request_id,
                agent_id: &receipt.agent_id,
                state: receipt_state_label(&receipt.state),
                goal_id: goal_id.as_deref(),
            })?
        );
        return Ok(());
    }

    println!(
        "submitted request {} (state: {})",
        receipt.request_id,
        receipt_state_label(&receipt.state)
    );
    if let Some(id) = goal_id.as_deref() {
        println!("goal_id: {id}");
    }

    if options.wait {
        stream_until_done(
            &resolved.client,
            &agent_id,
            goal_id.as_deref(),
            None,
            options.json,
        )
        .await?;
    }
    Ok(())
}

/// Interactive terminal chat over `prepare_goal`/`prepare_input` and SSE event streams.
pub async fn run_chat(ctx: &RemoteContext, options: ChatOptions) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = options
        .agent
        .unwrap_or_else(|| resolved.profile.agent_id.clone());
    let mut active_goal = options.goal;

    println!("Interactive chat for agent {agent_id}");
    println!("Commands: /status, /stop, /quit");

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        eprint!("> ");
        let Some(line) = lines.next_line().await.map_err(|source| CliError::Io {
            path: PathBuf::from("<stdin>"),
            source,
        })?
        else {
            break;
        };
        let input = line.trim();
        if input.is_empty() {
            continue;
        }
        match input {
            "/quit" | "/exit" => break,
            "/status" => {
                if let Some(goal_id) = active_goal.as_deref() {
                    let view = resolved
                        .client
                        .goal(agent_id.clone(), goal_id.to_owned())
                        .await?;
                    println!(
                        "goal {} phase={:?} version={}",
                        view.goal_id, view.phase, view.version
                    );
                } else {
                    println!("no active goal yet; type a message to start one");
                }
            }
            "/stop" => {
                if let Some(goal_id) = active_goal.as_deref() {
                    let view = resolved
                        .client
                        .goal(agent_id.clone(), goal_id.to_owned())
                        .await?;
                    let pending = resolved.client.prepare_stop(
                        agent_id.clone(),
                        view.goal_id,
                        view.version,
                    )?;
                    let receipt = resolved.client.submit(pending).await?;
                    println!(
                        "stop submitted (request={}, state={})",
                        receipt.request_id,
                        receipt_state_label(&receipt.state)
                    );
                } else {
                    println!("no active goal to stop");
                }
            }
            text => {
                let pending = if let Some(goal_id) = active_goal.as_deref() {
                    let view = resolved
                        .client
                        .goal(agent_id.clone(), goal_id.to_owned())
                        .await?;
                    resolved.client.prepare_input(
                        agent_id.clone(),
                        view.goal_id,
                        view.version,
                        text.to_owned(),
                        view.question_id,
                    )?
                } else {
                    let grant = ensure_active_grant(&resolved.client, &agent_id).await?;
                    resolved.client.prepare_goal(
                        agent_id.clone(),
                        grant,
                        text.to_owned(),
                        Vec::new(),
                    )?
                };
                let receipt = resolved.client.submit(pending).await?;
                if active_goal.is_none() {
                    active_goal = receipt.goal_id.clone();
                }
                println!(
                    "accepted request {} (state={})",
                    receipt.request_id,
                    receipt_state_label(&receipt.state)
                );
                if let Some(goal_id) = active_goal.as_deref() {
                    stream_until_done(&resolved.client, &agent_id, Some(goal_id), None, false)
                        .await?;
                }
            }
        }
    }
    Ok(())
}

/// Lists goals and their current execution phases for the active agent.
pub async fn run_ps(ctx: &RemoteContext, options: PsOptions) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = options
        .agent
        .unwrap_or_else(|| resolved.profile.agent_id.clone());
    let page = resolved.client.goals(agent_id, options.limit, None).await?;

    if options.json {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct GoalSummary {
            goal_id: String,
            phase: String,
            version: u64,
            objective: String,
        }
        let rows: Vec<_> = page
            .goals
            .into_iter()
            .map(|g| GoalSummary {
                goal_id: g.goal_id,
                phase: format!("{:?}", g.phase),
                version: g.version,
                objective: g.objective,
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }

    if page.goals.is_empty() {
        println!("No goals found.");
        return Ok(());
    }
    println!(
        "{:<24} {:<18} {:<8} OBJECTIVE",
        "GOAL_ID", "PHASE", "VERSION"
    );
    for goal in page.goals {
        println!(
            "{:<24} {:<18} {:<8} {}",
            goal.goal_id,
            format!("{:?}", goal.phase),
            goal.version,
            goal.objective
        );
    }
    Ok(())
}

/// Attaches to an agent's SSE event stream with optional `Last-Event-ID` resumption.
pub async fn run_attach(ctx: &RemoteContext, options: AttachOptions) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = options
        .agent
        .unwrap_or_else(|| resolved.profile.agent_id.clone());
    stream_until_done(
        &resolved.client,
        &agent_id,
        options.goal_id.as_deref(),
        options.last_event_id.as_deref(),
        options.json,
    )
    .await
}

/// Fetches the durable conversation transcript for a goal via OpenAPI HTTP.
pub async fn run_logs(ctx: &RemoteContext, options: LogsOptions) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = options
        .agent
        .unwrap_or_else(|| resolved.profile.agent_id.clone());
    let url = format!(
        "{}/v1/agents/{agent_id}/goals/{}/conversation",
        resolved.profile.endpoint.trim_end_matches('/'),
        options.goal_id
    );
    let response = reqwest::Client::new()
        .get(url)
        .bearer_auth(resolved.token.as_str())
        .send()
        .await?
        .error_for_status()?;
    let state: ConversationState = response.json().await?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&state)?);
        return Ok(());
    }
    println!(
        "Conversation {} (mode={:?}, entries={})",
        state.name,
        state.mode,
        state.view.entries.len()
    );
    for entry in state.view.entries {
        println!("{}", serde_json::to_string(&entry)?);
    }
    Ok(())
}

/// Lists or downloads and SHA-256-verifies published goal artifacts.
pub async fn run_pull(ctx: &RemoteContext, options: PullOptions) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = options
        .agent
        .unwrap_or_else(|| resolved.profile.agent_id.clone());
    let base = resolved.profile.endpoint.trim_end_matches('/');
    let http = reqwest::Client::new();

    let list_url = format!(
        "{base}/v1/agents/{agent_id}/goals/{}/artifacts",
        options.goal_id
    );
    let list_resp: GoalArtifactsResponse<PublishedArtifact> = http
        .get(list_url)
        .bearer_auth(resolved.token.as_str())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let Some(artifact_id) = options.artifact_id else {
        if options.json {
            println!("{}", serde_json::to_string_pretty(&list_resp)?);
        } else if list_resp.artifacts.is_empty() {
            println!("No artifacts published for goal {}.", options.goal_id);
        } else {
            println!("{:<36} {:<12} NAME", "ARTIFACT_ID", "BYTES");
            for artifact in list_resp.artifacts {
                println!(
                    "{:<36} {:<12} {}",
                    artifact.artifact_id, artifact.size_bytes, artifact.name
                );
            }
        }
        return Ok(());
    };

    let artifact_uuid = uuid::Uuid::parse_str(&artifact_id)
        .map_err(|_| CliError::InvalidArgument(format!("invalid artifact UUID `{artifact_id}`")))?;
    let meta = list_resp
        .artifacts
        .iter()
        .find(|item| item.artifact_id == artifact_uuid)
        .ok_or_else(|| {
            CliError::InvalidArgument(format!("artifact `{artifact_id}` not found on goal"))
        })?;

    let download_url = format!(
        "{base}/v1/agents/{agent_id}/goals/{}/artifacts/{artifact_id}",
        options.goal_id
    );
    let bytes = http
        .get(download_url)
        .bearer_auth(resolved.token.as_str())
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;

    let actual_hex = sha256_hex(&bytes);
    if actual_hex != meta.sha256 {
        return Err(CliError::Runtime(format!(
            "SHA-256 mismatch for artifact {artifact_id}: expected {}, got {actual_hex}",
            meta.sha256
        )));
    }

    fs::create_dir_all(&options.out_dir).map_err(|source| CliError::Io {
        path: options.out_dir.clone(),
        source,
    })?;
    let filename = Path::new(&meta.name)
        .file_name()
        .ok_or_else(|| CliError::InvalidArgument("artifact name has no filename".into()))?;
    let dest = options.out_dir.join(filename);
    fs::write(&dest, &bytes).map_err(|source| CliError::Io {
        path: dest.clone(),
        source,
    })?;

    if options.json {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct PullOutput {
            artifact_id: String,
            path: PathBuf,
            bytes: usize,
            sha256: String,
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&PullOutput {
                artifact_id,
                path: dest,
                bytes: bytes.len(),
                sha256: actual_hex,
            })?
        );
    } else {
        println!(
            "pulled {} ({} bytes, sha256:{})",
            dest.display(),
            bytes.len(),
            actual_hex
        );
    }
    Ok(())
}

/// Lists durable 7x24 schedules.
pub async fn run_schedule_list(
    ctx: &RemoteContext,
    agent: Option<String>,
    json: bool,
) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = agent.unwrap_or_else(|| resolved.profile.agent_id.clone());
    let schedules = resolved.client.list_schedules(&agent_id).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&schedules)?);
        return Ok(());
    }
    if schedules.is_empty() {
        println!("No schedules configured.");
        return Ok(());
    }
    println!("{:<36} {:<20} {:<8} NEXT_FIRE", "ID", "NAME", "ENABLED");
    for item in schedules {
        println!(
            "{:<36} {:<20} {:<8} {}",
            item.id, item.name, item.enabled, item.next_fire_at
        );
    }
    Ok(())
}

/// Creates a durable 7x24 cron or interval schedule.
pub async fn run_schedule_add(
    ctx: &RemoteContext,
    options: ScheduleAddOptions,
) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = options
        .agent
        .unwrap_or_else(|| resolved.profile.agent_id.clone());
    let grant = ensure_active_grant(&resolved.client, &agent_id).await?;
    let grant_id = uuid::Uuid::parse_str(&grant.id)
        .map_err(|_| CliError::InvalidArgument("invalid grant UUID".into()))?;
    let spec = match options.spec {
        ScheduleAddSpec::Cron(expression) => ScheduleSpec::Cron { expression },
        ScheduleAddSpec::EveryMs(interval_ms) => ScheduleSpec::EveryMs { interval_ms },
    };
    let command = GoalCommand::submit(
        options.prompt,
        Vec::new(),
        GoalGrant {
            id: grant.id,
            version: u64::try_from(grant.version).unwrap_or(1),
        },
    );
    let definition = ScheduleDefinition {
        name: options.name,
        spec,
        authorization: CommandAuthorization::Grant {
            id: grant_id,
            version: grant.version,
        },
        payload: serde_json::to_value(command)?,
        enabled: !options.disabled,
    };
    let created = resolved
        .client
        .create_schedule(&agent_id, &definition)
        .await?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&created)?);
    } else {
        println!(
            "created schedule {} ({}) next_fire={}",
            created.id, created.name, created.next_fire_at
        );
    }
    Ok(())
}

/// Deletes a durable 7x24 schedule.
pub async fn run_schedule_rm(
    ctx: &RemoteContext,
    schedule_id: String,
    agent: Option<String>,
) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = agent.unwrap_or_else(|| resolved.profile.agent_id.clone());
    resolved
        .client
        .delete_schedule(&agent_id, &schedule_id)
        .await?;
    println!("removed schedule {schedule_id}");
    Ok(())
}

/// Lists HMAC-SHA256 webhook triggers.
pub async fn run_webhook_list(
    ctx: &RemoteContext,
    agent: Option<String>,
    json: bool,
) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = agent.unwrap_or_else(|| resolved.profile.agent_id.clone());
    let webhooks = resolved.client.list_webhooks(&agent_id).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&webhooks)?);
        return Ok(());
    }
    if webhooks.is_empty() {
        println!("No webhook triggers configured.");
        return Ok(());
    }
    println!("{:<36} {:<20} ENABLED", "ID", "NAME");
    for item in webhooks {
        println!("{:<36} {:<20} {}", item.id, item.name, item.enabled);
    }
    Ok(())
}

/// Creates a declarative pre-filtered HMAC-SHA256 webhook trigger.
pub async fn run_webhook_add(
    ctx: &RemoteContext,
    options: WebhookAddOptions,
) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = options
        .agent
        .unwrap_or_else(|| resolved.profile.agent_id.clone());

    let secret = match (options.secret, options.secret_env) {
        (Some(secret), _) => secret,
        (None, Some(var)) => std::env::var(&var).map_err(|_| {
            CliError::InvalidArgument(format!("webhook secret env `{var}` is not set"))
        })?,
        (None, None) => {
            return Err(CliError::InvalidArgument(
                "provide --secret or --secret-env".into(),
            ));
        }
    };

    let mut headers = BTreeMap::new();
    for entry in options.headers {
        let (k, v) = entry.split_once('=').ok_or_else(|| {
            CliError::InvalidArgument(format!("invalid --header `{entry}` (expected KEY=VALUE)"))
        })?;
        headers.insert(k.to_owned(), v.to_owned());
    }
    let mut json_rules = Vec::new();
    for entry in options.json_eq {
        let (path, raw_val) = entry.split_once('=').ok_or_else(|| {
            CliError::InvalidArgument(format!("invalid --json-eq `{entry}` (expected PATH=VALUE)"))
        })?;
        let value = serde_json::from_str(raw_val)
            .unwrap_or_else(|_| serde_json::Value::String(raw_val.to_owned()));
        json_rules.push(JsonFieldRule {
            path: path.to_owned(),
            condition: JsonMatchCondition::Equals { value },
        });
    }
    for path in options.json_exists {
        json_rules.push(JsonFieldRule {
            path,
            condition: JsonMatchCondition::Exists,
        });
    }

    let grant = ensure_active_grant(&resolved.client, &agent_id).await?;
    let grant_id = uuid::Uuid::parse_str(&grant.id)
        .map_err(|_| CliError::InvalidArgument("invalid grant UUID".into()))?;
    let command = GoalCommand::submit(
        options.prompt,
        Vec::new(),
        GoalGrant {
            id: grant.id,
            version: u64::try_from(grant.version).unwrap_or(1),
        },
    );
    let definition = WebhookTriggerDefinition {
        name: options.name,
        secret,
        filter: WebhookFilter {
            headers,
            json_rules,
        },
        authorization: CommandAuthorization::Grant {
            id: grant_id,
            version: grant.version,
        },
        payload: serde_json::to_value(command)?,
        enabled: !options.disabled,
    };
    let created = resolved
        .client
        .create_webhook(&agent_id, &definition)
        .await?;
    if options.json {
        println!("{}", serde_json::to_string_pretty(&created)?);
    } else {
        println!("created webhook {} ({})", created.id, created.name);
    }
    Ok(())
}

/// Deletes a webhook trigger.
pub async fn run_webhook_rm(
    ctx: &RemoteContext,
    webhook_id: String,
    agent: Option<String>,
) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = agent.unwrap_or_else(|| resolved.profile.agent_id.clone());
    resolved
        .client
        .delete_webhook(&agent_id, &webhook_id)
        .await?;
    println!("removed webhook {webhook_id}");
    Ok(())
}

/// Shows RSI learning standing, changes, or held candidates.
pub async fn run_evolve_status(
    ctx: &RemoteContext,
    agent: Option<String>,
    json: bool,
) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = agent.unwrap_or_else(|| resolved.profile.agent_id.clone());
    let view = resolved.client.learning(agent_id).await?;
    if json {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct StandingOut {
            version: u64,
            in_use: u64,
            archived: u64,
            kinds: u64,
            recurring: u64,
            shelved: u64,
            corrections: u64,
            held: u64,
            spent_usd: f64,
            hold_for_review: bool,
            weekly_budget_usd: Option<f64>,
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&StandingOut {
                version: view.version,
                in_use: view.in_use,
                archived: view.archived,
                kinds: view.kinds,
                recurring: view.recurring,
                shelved: view.shelved,
                corrections: view.corrections_count,
                held: view.held_count,
                spent_usd: view.spent_usd,
                hold_for_review: view.settings.hold_for_review,
                weekly_budget_usd: view.settings.weekly_budget_usd,
            })?
        );
    } else {
        println!("RSI standing (version={}):", view.version);
        println!(
            "  in_use={} archived={} held={}",
            view.in_use, view.archived, view.held_count
        );
        println!(
            "  spent_usd=${:.4} weekly_budget={:?} hold_for_review={}",
            view.spent_usd, view.settings.weekly_budget_usd, view.settings.hold_for_review
        );
    }
    Ok(())
}

/// Lists RSI learning changes.
pub async fn run_evolve_changes(
    ctx: &RemoteContext,
    agent: Option<String>,
    json: bool,
) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = agent.unwrap_or_else(|| resolved.profile.agent_id.clone());
    let view = resolved.client.learning(agent_id).await?;
    if json {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct ChangeOut {
            id: String,
            added: String,
            kind: String,
            archived: bool,
            text: String,
        }
        let rows: Vec<_> = view
            .changes
            .into_iter()
            .map(|c| ChangeOut {
                id: c.id,
                added: c.added,
                kind: c.kind,
                archived: c.archived,
                text: c.text,
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else if view.changes.is_empty() {
        println!("No RSI changes recorded.");
    } else {
        for c in view.changes {
            println!("{} [{} archived={}] {}", c.id, c.kind, c.archived, c.text);
        }
    }
    Ok(())
}

/// Lists held RSI candidates awaiting owner approval or rejection.
pub async fn run_evolve_held(
    ctx: &RemoteContext,
    agent: Option<String>,
    json: bool,
) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = agent.unwrap_or_else(|| resolved.profile.agent_id.clone());
    let view = resolved.client.learning(agent_id).await?;
    if json {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct HeldOut {
            id: String,
            kind: String,
            failure: String,
            text: String,
        }
        let rows: Vec<_> = view
            .held
            .into_iter()
            .map(|h| HeldOut {
                id: h.id,
                kind: h.kind,
                failure: h.failure,
                text: h.text,
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else if view.held.is_empty() {
        println!("No held RSI candidates.");
    } else {
        for h in view.held {
            println!("{} [{}]: {} ({})", h.id, h.kind, h.text, h.failure);
        }
    }
    Ok(())
}

/// Approves, rejects, or undoes an RSI item.
pub async fn run_evolve_action(
    ctx: &RemoteContext,
    agent: Option<String>,
    action: LearningAction,
) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = agent.unwrap_or_else(|| resolved.profile.agent_id.clone());
    resolved.client.act_on_learning(agent_id, action).await?;
    println!("RSI action applied.");
    Ok(())
}

/// Updates RSI settings.
pub async fn run_evolve_settings(
    ctx: &RemoteContext,
    options: EvolveSettingsOptions,
) -> Result<(), CliError> {
    let resolved = resolve_client(ctx).await?;
    let agent_id = options
        .agent
        .unwrap_or_else(|| resolved.profile.agent_id.clone());
    let change = LearningSettingsChange {
        weekly_budget_usd: if options.clear_budget {
            NumberChange::Clear
        } else if let Some(value) = options.weekly_budget {
            NumberChange::Set { value }
        } else {
            NumberChange::Unchanged
        },
        regular_model: match options.regular_model {
            Some(value) => TextChange::Set { value },
            None => TextChange::Unchanged,
        },
        strong_model: match options.strong_model {
            Some(value) => TextChange::Set { value },
            None => TextChange::Unchanged,
        },
        hold_for_review: options.hold_for_review,
    };
    let updated = resolved
        .client
        .update_learning_settings(agent_id, change)
        .await?;
    if options.json {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct SettingsOut {
            weekly_budget_usd: Option<f64>,
            regular_model: Option<String>,
            strong_model: Option<String>,
            hold_for_review: bool,
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&SettingsOut {
                weekly_budget_usd: updated.weekly_budget_usd,
                regular_model: updated.regular_model,
                strong_model: updated.strong_model,
                hold_for_review: updated.hold_for_review,
            })?
        );
    } else {
        println!(
            "updated RSI settings: weekly_budget={:?} hold_for_review={}",
            updated.weekly_budget_usd, updated.hold_for_review
        );
    }
    Ok(())
}

async fn resolve_client(ctx: &RemoteContext) -> Result<ResolvedClient, CliError> {
    let config_path = resolve_client_config_path(ctx.config_path.as_deref())?;
    let config = load_client_config(&config_path)?;
    let profile_name = ctx
        .profile
        .as_deref()
        .or(config.default_profile.as_deref())
        .ok_or_else(|| {
            CliError::ProfileNotFound(
                "no active profile configured; run `gesang login --endpoint <url>` first".into(),
            )
        })?;
    let profile =
        config.profiles.get(profile_name).cloned().ok_or_else(|| {
            CliError::ProfileNotFound(format!("profile `{profile_name}` not found"))
        })?;
    let token = resolve_token(profile.token_env.as_deref(), profile.token_file.as_deref())?;
    let client = Client::new(
        profile.endpoint.clone(),
        Some(token.as_str().to_owned()),
        profile.allow_insecure_local,
    )?;
    Ok(ResolvedClient {
        client,
        profile,
        token,
    })
}

async fn ensure_active_grant(client: &Client, agent_id: &str) -> Result<GrantView, CliError> {
    let session = client.session().await?;
    if let Some(grant) = session.grant
        && grant.revoked_at.is_none()
    {
        return Ok(grant);
    }
    Ok(client
        .select_permission(agent_id.to_owned(), Permission::FullAccess, Vec::new())
        .await?)
}

async fn stream_until_done(
    client: &Client,
    agent_id: &str,
    goal_id: Option<&str>,
    last_event_id: Option<&str>,
    json: bool,
) -> Result<(), CliError> {
    let mut stream = client
        .events(agent_id, last_event_id, goal_id, None)
        .await?;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                eprintln!("\ndetached from SSE stream (cloud execution continues)");
                break;
            }
            next = stream.next() => {
                match next? {
                    Some(event) => {
                        let terminal = is_terminal_event(&event);
                        if json {
                            println!("{}", serde_json::to_string(&event)?);
                        } else {
                            print_event(&event);
                        }
                        if terminal {
                            break;
                        }
                    }
                    None => break,
                }
            }
        }
    }
    Ok(())
}

fn print_event(event: &AgentEvent) {
    let cursor = event
        .event_id
        .clone()
        .unwrap_or_else(|| event.id.to_string());
    match event.kind {
        AgentEventKind::Snapshot => {
            let status = event
                .state
                .as_ref()
                .and_then(|s| s.get("status").or_else(|| s.pointer("/snapshot/status")))
                .and_then(|v| v.as_str())
                .unwrap_or("snapshot");
            println!("[{cursor}] goal={:?} status={status}", event.goal_id);
        }
        AgentEventKind::Update => {
            println!(
                "[{cursor}] update goal={:?} changed={}",
                event.goal_id,
                event.changed_paths.as_ref().map_or_else(
                    || "{}".into(),
                    |v| serde_json::to_string(v).unwrap_or_else(|_| "{}".into())
                )
            );
        }
        AgentEventKind::ResyncRequired => {
            println!("[{cursor}] resync_required");
        }
        AgentEventKind::GoalUpdated => {
            let status = event
                .data
                .as_ref()
                .and_then(|d| d.get("status"))
                .and_then(|v| v.as_str())
                .unwrap_or("updated");
            println!(
                "[{cursor}] goal.updated goal={:?} status={status}",
                event.goal_id
            );
        }
        AgentEventKind::ConversationLive => {
            println!(
                "[{cursor}] conversation.live conversation={:?}",
                event.conversation_id
            );
        }
        AgentEventKind::ConversationEntry => {
            println!(
                "[{cursor}] conversation.entry conversation={:?}",
                event.conversation_id
            );
        }
        AgentEventKind::RsiUpdated => {
            println!("[{cursor}] rsi.updated");
        }
        AgentEventKind::Reset => {
            println!("[reset] cursor expired; refresh snapshots");
        }
    }
}

fn is_terminal_event(event: &AgentEvent) -> bool {
    let status = event
        .state
        .as_ref()
        .and_then(|s| s.get("status").or_else(|| s.pointer("/snapshot/status")))
        .or_else(|| event.data.as_ref().and_then(|d| d.get("status")))
        .and_then(|v| v.as_str());
    matches!(status, Some("completed" | "stopped" | "failed"))
}

fn receipt_state_label(state: &gesang_client::ReceiptState) -> &'static str {
    match state {
        gesang_client::ReceiptState::Pending => "pending",
        gesang_client::ReceiptState::Accepted => "accepted",
        gesang_client::ReceiptState::Rejected => "rejected",
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
