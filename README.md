<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/gesang-flower-dark.svg">
    <img src="docs/assets/gesang-flower-light.svg" alt="gesang emblem" width="148" height="148">
  </picture>

  <h1>gesang</h1>

  <p>
    <strong>Self-hosted dynamic multi-host command, memory, and document-lineage hub for personal AI agents.</strong>
  </p>

  <p>
    Control any number of macOS and Linux agent hosts from one SQLite-backed control plane and an ultra-light, zero-local-storage, no-GMS Android app.
  </p>

  <p>
    <a href="https://github.com/CodePrometheus/gesang/actions/workflows/ci.yml"><img src="https://github.com/CodePrometheus/gesang/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-18181B.svg" alt="License: Apache-2.0"></a>
    <a href="rust-toolchain.toml"><img src="https://img.shields.io/badge/rust-1.100%2B-18181B.svg" alt="Rust 1.100+"></a>
    <a href="apps/android"><img src="https://img.shields.io/badge/android-no--GMS%20%7C%20UnifiedPush-18181B.svg" alt="Android no-GMS"></a>
  </p>
</div>

---

## Why gesang

Running coding agents across multiple laptops, workstations, and cloud Linux hosts quickly fragments approvals, memory, and specifications. **gesang** gives a single decision-maker one calm, auditable control plane without opening inbound ports on development machines or relying on Google Mobile Services:

- **Dynamic `1..N` Multi-Host Fleet** — Enroll any number of macOS and Linux machines via outbound WebSocket tunnels (`gesang-node`). Inspect live sessions across CLI agents, interactive terminal multiplexers, and workspace chats, send instructions, spawn allowlisted workspaces, and arbitrate permission prompts race-safely from Web or mobile.
- **Progressive Global Memory Hub & Dynamic MCP** — SQLite FTS5 + bi-temporal (`valid_at` / `invalid_at`) global rules governed strictly by human approval. The Hub pushes a compact index (`<= 4,000` chars) to each node's RAM over the tunnel for sub-15ms `SessionStart` (`startup|compact`) injection with loud offline degradation, while `gesang-mcp` delivers cross-tool instructions, 2-step recall (`memory_search` -> `memory_get`), and live `notifications/tools/list_changed` updates to any MCP-compatible agent.
- **Document Lineage DAG with Hard Drift Blocking** — Track `idea -> spec -> plan -> pr` documents with cycle rejection, optimistic concurrency (`expectedRevision`), full ancestor drift detection, hard `409 Conflict` freeze blocking when upstream specs move, and atomic mobile `ApprovalFreeze` promotion.
- **Automatic Cross-Node Decision Distillation** — Periodically (or on demand via `POST /v1/memory/distill`) distills recurring human denials and corrections across hosts into candidate memories with FTS5 deduplication, superseding links, and a weekly candidate budget — never auto-activating without human sign-off.
- **Ultra-Light, Zero-Local-Storage, No-GMS Android Console** — Pure Jetpack Compose + Rust UniFFI (`arm64-v8a`), zero Firebase/GMS dependencies, zero local transcript SQLite or draft persistence on the phone (only `< 2 KB` AndroidKeyStore-encrypted OAuth2 session, UnifiedPush endpoint, and theme preference), and opaque zero-content UnifiedPush wakeups.

## Architecture

```mermaid
flowchart LR
    CONSOLE["Web Console & No-GMS Android App"] -->|OAuth2 PKCE + SSE| HUB["gesang Hub (Axum + SQLite WAL/FTS5)"]
    PUSH["UnifiedPush Distributor (e.g. ntfy)"] -->|Opaque v1 Locator| CONSOLE
    HUB -->|SSRF-Guarded HTTPS Push| PUSH
    NODE_A["gesang-node (macOS Host Daemon)"] <-->|Outbound WSS + RAM Memory Sync| HUB
    NODE_B["gesang-node (Linux Host Daemon)"] <-->|Outbound WSS + RAM Memory Sync| HUB
    RUNTIMES["Local Agent Runtimes (CLI · Terminal · IDE · Multiplexers)"] <-->|Lifecycle Hooks / Bridges| NODE_A
    RUNTIMES <-->|Lifecycle Hooks / Bridges| NODE_B
    MCP["gesang-mcp (Stdio JSON-RPC · Dynamic Catalog)"] -->|Read / Propose / Drift-Check| HUB
```

## Quick Start

### 1. Build and Run the Hub

```sh
cargo build --release --bin gesang --bin gesang-node --bin gesang-mcp

./target/release/gesang init --data-dir ./gesang-data --driver local
./target/release/gesang doctor --config ./gesang-data/gesang.toml
./target/release/gesang serve --config ./gesang-data/gesang.toml --bind 127.0.0.1:8787
```

Issue a one-time OAuth2 invite for your phone and an enrollment token for each host machine:

```sh
./target/release/gesang invite issue --config ./gesang-data/gesang.toml
./target/release/gesang node invite --config ./gesang-data/gesang.toml --name dev-box --tag linux
./target/release/gesang node list --config ./gesang-data/gesang.toml
./target/release/gesang node revoke --config ./gesang-data/gesang.toml <node-id>
```

### 2. Enroll a macOS or Linux Host (`gesang-node`)

```sh
gesang-node enroll --hub https://hub.example.com --token-file /path/to/enroll.token --name dev-box
gesang-node hooks install --target claude-code   # or: gemini | codex | generic
gesang-node service generate --adapter auto --workspace-root /path/to/workspaces --install
```

- `--adapter auto` always enables the universal CLI & lifecycle-hook runtime on both **macOS** and **Linux**, and automatically enables the workspace multiplexer bridge when installed.
- On **Linux**, `service generate --install` writes a hardened `systemd --user` unit (`NoNewPrivileges=true`, `PrivateTmp=true`).
- On **macOS**, it writes a `launchd` LaunchAgent wrapped in `/usr/bin/caffeinate -dimsu`.
- Set `GESANG_MEMORY_INJECT=0` in any subagent environment to suppress `SessionStart` memory injection for that session.

### Supported Agent Integrations

`gesang` separates **capability** (`workspace_chat`, `terminal_session`, `cli_agent`, `cloud_sandbox`) from **runtime** (`claude`, `codex`, `gemini`, `orca`, or custom harnesses):

- **Any MCP-capable agent** (Claude Code, Codex CLI, Gemini CLI, Cursor, etc.): connect `gesang-mcp` over stdio for dynamic catalog tools, 2-step memory recall, and lineage drift enforcement.
- **Lifecycle-hook CLIs**: run `gesang-node hooks install --target <claude-code|gemini|codex|generic>` to wire loopback `gesang-node hook <event>` callbacks with zero inbound ports.
- **Optional workspace multiplexers**: load [`plugins/orca-gesang-bridge`](plugins/orca-gesang-bridge/) on hosts running Orca to stream real-time chat and terminal status updates into the same fleet view.

### 3. Connect `gesang-mcp`

`gesang-mcp` reads the enrolled `gesang-node` state directory automatically and serves the 13 baseline read/propose/section/drift tools plus any owner-published dynamic Hub tools (with **physically zero approve, freeze, revoke, or delete tools**):

```json
{
  "mcpServers": {
    "gesang": {
      "command": "gesang-mcp"
    }
  }
}
```

### 4. Android App (No-GMS / UnifiedPush)

See [`apps/android/README.md`](apps/android/README.md) for local build instructions, `ntfy` distributor setup, and OEM background delivery tips. Prebuilt debug APKs and Light/Dark emulator visual test artifacts are produced automatically by [`.github/workflows/ci.yml`](.github/workflows/ci.yml).

## Security Model

gesang is designed around least privilege and zero trust in remote execution nodes:

- **Strict OAuth2 PKCE (`S256`) & Scoped Devices**: Rejects `plain` challenges, accepts one-time invite codes only via `POST` form bodies (never URL query strings), enforces device `scopes` (`gesang:owner` vs read-only `gesang:read`), detects refresh-token replay with immediate family revocation, and terminates active SSE streams instantly when a device is revoked.
- **Human-Only Atomic `ApprovalFreeze`**: Node tokens and `gesang-mcp` can only propose memories or lineage freezes. Only an authenticated owner with write scope can approve or reject them, settled fail-closed inside a single SQLite transaction that refuses to freeze drifted documents or let nodes tamper with frozen lineage.
- **DNS-Rebinding-Safe SSRF Defense & Zero-Content Push**: UnifiedPush delivery uses a custom DNS resolver pinning validated public IPs at connect time (blocking private, loopback, link-local, metadata, and IPv6 transition ranges) with HTTP redirects disabled. Push payloads carry strictly opaque v1 locators — never prompts, titles, memories, or secrets.
- **Host Isolation Controls**: `gesang-node` binds its hook server strictly to `127.0.0.1` with constant-time `X-Gesang-Hook-Token` auth, enforces `--workspace-root` canonicalization against symlink traversal, defends CLI subprocesses against argument injection (`--` and `--flag=value`), scrubs parent environment variables for managed runtimes (`.env_clear()`), and requires HTTPS/WSS for non-loopback hubs.

## Container Deployment

The multi-stage [`Dockerfile`](Dockerfile) builds `gesang`, `gesang-node`, and `gesang-mcp` into a minimal `debian:bookworm-slim` runtime running as non-root (`uid=10001`, `gid=10001`, compatible with `readOnlyRootFilesystem: true`) with SQLite data at `/var/lib/gesang` on port `8080`:

| Environment Variable | Purpose | Default |
| --- | --- | --- |
| `GESANG_DATA_DIR` | Persistent SQLite & key directory | `/var/lib/gesang` |
| `GESANG_BIND_ADDR` | HTTP listen address when `--bind` is omitted | `0.0.0.0:8080` |
| `GESANG_PUBLIC_ORIGIN` | Public HTTPS origin advertised at `/.well-known/gesang-configuration` | — |
| `GESANG_PUSH_ALLOWED_ORIGINS` | Comma-separated allowlist of HTTPS UnifiedPush origins | — |

## Repository Layout

| Path | Contents |
| --- | --- |
| [`crates/gesang-api`](crates/gesang-api/) | OpenAPI 3.1, SSE, multi-host, memory, lineage, and push wire contracts |
| [`crates/gesang-core`](crates/gesang-core/) | Embeddable kernel, capabilities, triggers, and unified SQLite + FTS5 store |
| [`crates/gesang-host`](crates/gesang-host/) | [`GesangHostBuilder`](docs/embedding.md), WS tunnel, SSE hubs, memory/lineage routes, RSI distillation, SSRF-safe push |
| [`crates/gesang-cli`](crates/gesang-cli/) | Single-binary `gesang` server/CLI with built-in OAuth2 PKCE and process runtime driver |
| [`crates/gesang-node`](crates/gesang-node/) | Universal outbound multi-host agent daemon with pluggable CLI, hook, and workspace-multiplexer drivers |
| [`crates/gesang-mcp`](crates/gesang-mcp/) | Pure-Rust stdio JSON-RPC 2.0 MCP server with dynamic Hub catalog & `notifications/tools/list_changed` |
| [`crates/gesang-client`](crates/gesang-client/) | Pure-Rust UniFFI client transport, Hub SSE observer, SDUI bootstrap, and delta OTA |
| [`crates/gesang-services`](crates/gesang-services/) | Local/Kubernetes runtime providers and scoped service authorization |
| [`crates/gesang-plugins`](crates/gesang-plugins/) | Scoped service dependencies and plugin lifecycle coordination |
| [`plugins/orca-gesang-bridge`](plugins/orca-gesang-bridge/) | Thin trusted-worker Orca plugin forwarding session status updates over loopback |
| [`apps/android`](apps/android/) | Native Jetpack Compose zero-local-storage no-GMS Android app with SDUI & silent `PackageInstaller` OTA |
| [`xtask`](xtask/) | Workspace formatting, clippy, SQLite migration validation, and transactional test runner |
| [`docs`](docs/) | [CLI](docs/cli.md), [API](docs/api.md), [Embedding](docs/embedding.md), [Runtimes](docs/runtimes.md), [Architecture](docs/architecture.md), and [Rust conventions](docs/rust.md) |

## Server-Driven Runtime & Delta OTA

- **Live Node Policy (`PUT /v1/runtime/node-policy`)**: Push timeouts, polling intervals, SessionStart headers/banners, Review Council limits, and extra secret redaction patterns to connected `gesang-node` daemons over WebSocket (`policy_snapshot`) without restarting.
- **Dynamic MCP Catalog (`GET /v1/mcp/catalog`, `POST /v1/mcp/call`)**: Override tool descriptions, hide baseline tools, or add declarative Hub-backed tools; connected `gesang-mcp` servers receive `mcp.catalog_updated` over SSE and emit `notifications/tools/list_changed`.
- **SDUI Bootstrap (`GET /v1/ui/bootstrap`)**: Serve declarative banners, theme overrides, feature flags, and safe action cards (8 whitelisted primitives) with `ETag` / `304 Not Modified` caching to both Web and Android clients.
- **Hot Web Console Bundle (`POST /v1/releases/web-bundle`)**: Atomically swap the static Web Console bundle served from `GESANG_WEB_BUNDLE_DIR/current` and notify browsers via SSE `ui.reload_available`.
- **Zstd Binary Delta & Silent Android OTA (`GET /v1/releases/delta/{artifact}`)**: Generate and apply Zstd `ref_prefix` binary diffs with constant-time SHA-256 verification and HTTP `Range` (`206`/`416`) resume, paired with Android `PackageInstaller.Session` silent updates (`UPDATE_PACKAGES_WITHOUT_USER_ACTION`).

## Verification

```sh
cargo xtask check-sql
cargo xtask check
cargo xtask test-store
```

## Contributing & Security

- Please read [`CONTRIBUTING.md`](CONTRIBUTING.md), [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md), and [`docs/rust.md`](docs/rust.md). All commits require DCO sign-off (`git commit -s`).
- To report a vulnerability privately, follow [`SECURITY.md`](SECURITY.md).

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
