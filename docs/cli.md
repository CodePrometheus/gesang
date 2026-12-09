# `gesang` CLI and Server

`gesang` is a single Rust binary (`crates/gesang-cli`) that provides both the self-hosted control-plane server and the remote OpenAPI 3.1 + SSE client CLI.

## Installation

Build from the workspace:

```sh
cargo build --release -p gesang-cli
./target/release/gesang --help
```

## Quick Start (Self-Hosted)

Initialize a local deployment directory with `0600` encryption keys, an owner bearer token, an initialized SQLite coordination database, and `gesang.toml`:

```sh
gesang init --data-dir ./gesang-data --driver local
gesang doctor --config ./gesang-data/gesang.toml
gesang serve --config ./gesang-data/gesang.toml --bind 127.0.0.1:8787
```

To serve the static PWA frontend alongside the API and OpenAPI/SSE gateway:

```sh
gesang serve --config ./gesang-data/gesang.toml --bind 127.0.0.1:8787 --web-dir ./apps/web/dist
```

`gesang serve` handles `SIGINT` and `SIGTERM` gracefully: it stops admitting new HTTP requests, finishes any in-flight `Kernel::run_recovery` cycle, and then exits.

## Multi-Profile Client Configuration

Client profiles are stored in `~/.config/gesang/config.toml` (or the path in `GESANG_CONFIG`, or `--client-config <path>`). Profiles store only `endpoint`, `agent_id`, `token_env` / `token_file`, and `allow_insecure_local`—raw bearer tokens are never written to the client config or printed to stdout/stderr.

Authenticate and bind a profile:

```sh
gesang login \
  --endpoint http://127.0.0.1:8787 \
  --profile local \
  --token-file ./gesang-data/keys/owner.token
```

Switch between deployments using `--profile <name>`:

```sh
gesang --profile prod ps
```

## Server Operations

- `gesang init [--data-dir <dir>] [--driver local|kubernetes] [--force]`
  - Creates `keys/payload.key`, `keys/control.key`, `keys/owner.token` (`0600`), `gesang.sqlite`, and `gesang.toml`.
- `gesang serve [--config <path>] [--bind <addr>] [--web-dir <dir>]`
  - Runs the `Store` (SQLite or PostgreSQL), `LocalRuntimeProvider` or `KubernetesRuntimeProvider`, `Kernel::run_recovery` (7x24 schedules, webhook delivery, and idle scale-to-zero), `GesangHostBuilder` OpenAPI 3.1 + SSE routes, and optional static SPA hosting.
- `gesang doctor [--config <path>] [--json]`
  - Verifies configuration, key/token permissions, database connectivity, `RuntimeCapabilities`, driver binary/cluster prerequisites, and optional `--web-dir`.

## Remote Control Commands

All remote commands speak exclusively over OpenAPI 3.1 HTTP and SSE (`gesang-client`):

### Goals and Interactive Chat

```sh
# Submit a goal with an idempotent UUIDv4 requestId and stream SSE progress
gesang run "Summarize yesterday's logs" --wait

# Submit with a specific model or JSON output
gesang run "Run diagnostics" --model openai/gpt-5 --json

# Interactive terminal chat (Ctrl-C or /quit detaches without stopping cloud work)
gesang chat
gesang chat --goal <goal_id>

# List goals, attach to SSE with Last-Event-ID, and read transcripts
gesang ps --limit 20
gesang attach <goal_id> --last-event-id 42
gesang logs <goal_id>
```

### Artifacts (SHA-256 Verified)

```sh
# List published artifacts for a goal
gesang pull <goal_id>

# Download and verify SHA-256 digest
gesang pull <goal_id> <artifact_id> --out ./artifacts
```

### 7x24 Schedules

```sh
gesang schedule list
gesang schedule add --name nightly --cron "0 2 * * *" --prompt "Run nightly audit"
gesang schedule add --name heartbeat --every-ms 60000 --prompt "Check health"
gesang schedule rm <schedule_id>
```

### HMAC-SHA256 Pre-Filtered Webhooks

```sh
gesang webhook list
gesang webhook add \
  --name ci-failure \
  --secret-env WEBHOOK_SECRET \
  --header X-Event=workflow_run \
  --json-eq action=completed \
  --json-exists repository.full_name \
  --prompt "Inspect the failed CI run"
gesang webhook rm <webhook_id>
```

### Recursive Self-Improvement (RSI)

```sh
gesang evolve status
gesang evolve changes
gesang evolve held
gesang evolve approve <candidate_id>
gesang evolve reject <candidate_id>
gesang evolve undo <change_id>
gesang evolve settings --weekly-budget 10.0 --hold-for-review true
```
