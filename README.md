<p>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/gesang-flower-dark.svg">
    <img src="docs/assets/gesang-flower-light.svg" alt="Gesang flower" width="80" height="80">
  </picture>
</p>

# gesang

A self-hosted personal cloud agent.

gesang is built for work that continues after you leave the conversation. Give your agent a goal, return to its progress, answer when it needs you, and collect verified results. Your server owns execution; your clients are thin interfaces over OpenAPI 3.1 and Server-Sent Events (SSE).

## Quick Start

Build and run the single-binary `gesang` server and CLI:

```sh
cargo build --release -p gesang-cli
./target/release/gesang init --data-dir ./gesang-data --driver local
./target/release/gesang doctor --config ./gesang-data/gesang.toml
./target/release/gesang serve --config ./gesang-data/gesang.toml --bind 127.0.0.1:8787
```

In another terminal, authenticate and submit a goal:

```sh
./target/release/gesang login --endpoint http://127.0.0.1:8787 --token-file ./gesang-data/keys/owner.token
./target/release/gesang run "Check workspace health" --wait
```

See the [CLI and server guide](docs/cli.md) for multi-profile management, 7x24 schedules, HMAC-SHA256 pre-filtered webhooks, artifact downloads, and RSI controls.

## Architecture

gesang runs either as a standalone single-binary server (`gesang serve`) or embedded inside an existing Rust application via [`GesangHostBuilder`](docs/embedding.md). Each logical agent has one controlling deployment and one fenced storage writer at a time.

```mermaid
flowchart LR
    CLI[gesang CLI] --> GW[GesangHost OpenAPI 3.1 + SSE]
    SDK["@gesang/sdk & Web UI"] --> GW
    GW --> K[gesang-core Kernel]
    K --> DB[(SQLite / PostgreSQL)]
    K --> DRV[Local or Kubernetes InstanceProvider]
    DRV --> ENG[Per-user Execution Runtime]
```

- **`gesang-core`**: Owns delegated authorization, durable command delivery, `RuntimeCapabilities` fail-closed admission, 7x24 schedules, webhook pre-filtering, idle scale-to-zero, and wake records.
- **`gesang-host`**: Provides [`GesangHostBuilder`](docs/embedding.md) and the unified OpenAPI 3.1 + SSE (`Last-Event-ID`) gateway.
- **`gesang-services`**: Provides the official `LocalRuntimeProvider` and `KubernetesRuntimeProvider` drivers.
- **`gesang-client` & `gesang-cli`**: Pure-Rust client library and single-binary `gesang` CLI/server.

## Runtime Drivers

Every `InstanceProvider` declares explicit [`RuntimeCapabilities`](docs/runtimes.md) and fails closed if a deployment policy requires capabilities the driver cannot guarantee:

| Driver / Class | Isolation Level | Survives Controller Restart | Fencing Capabilities | Scale to Zero |
| --- | --- | --- | --- | --- |
| `LocalRuntimeProvider` (`docker` / `podman` / `bwrap`) | `ProcessNamespace` | `true` | `ProcessTermination` | `true` |
| `KubernetesRuntimeProvider` (`NativeLinux`) | `ProcessNamespace` | `true` | `ProcessTermination`, `StorageRevocation` | `true` |
| `KubernetesRuntimeProvider` (`GVisor`) | `UserSpaceKernel` | `false` | `ProcessTermination`, `StorageRevocation` | `true` |
| `KubernetesRuntimeProvider` (`KataMicroVm` / `NitroSandbox`) | `HardwareMicroVm` | `true` | `ProcessTermination`, `StorageRevocation` | `true` |

See [the runtime driver guide](docs/runtimes.md) for configuration and fencing details.

## Embedding and TypeScript SDK

- **Rust hosts**: Use `GesangHostBuilder` in `gesang-host` to mount the full OpenAPI 3.1 + SSE router into an existing Axum service. See the [embedding guide](docs/embedding.md) and [API reference](docs/api.md).
- **TypeScript / Web**: `@gesang/sdk` (`packages/sdk`) provides a typed OpenAPI 3.1 + SSE client and isolated out-of-process extension helpers, paired with the static PWA frontend in `apps/web` (which `gesang serve --web-dir` can serve directly).

## Repository Guide

| Path | Contents |
| --- | --- |
| [`crates/gesang-api`](crates/gesang-api/) | Shared OpenAPI 3.1 and SSE platform contracts |
| [`crates/gesang-core`](crates/gesang-core/) | Embeddable kernel, capabilities, 7x24 triggers, and transactional storage |
| [`crates/gesang-host`](crates/gesang-host/) | `GesangHostBuilder`, OpenAPI 3.1 spec generation, SSE hub, and execution bridge |
| [`crates/gesang-services`](crates/gesang-services/) | `LocalRuntimeProvider`, `KubernetesRuntimeProvider`, and authorized resource services |
| [`crates/gesang-plugins`](crates/gesang-plugins/) | Scoped service dependencies and plugin lifecycle coordination |
| [`crates/gesang-client`](crates/gesang-client/) | Pure-Rust OpenAPI + SSE client transport and state cache |
| [`crates/gesang-cli`](crates/gesang-cli/) | Single-binary `gesang` CLI and self-hosted server |
| [`xtask`](xtask/) | Workspace formatting, lint, SQLx, and test runner |
| [`docs`](docs/) | [CLI](docs/cli.md), [API](docs/api.md), [Embedding](docs/embedding.md), [Runtimes](docs/runtimes.md), [Architecture](docs/architecture.md), and [Rust conventions](docs/rust.md) |

## Development

Read the [contribution guide](CONTRIBUTING.md) and [Rust conventions](docs/rust.md). The repository pins its toolchain in [`rust-toolchain.toml`](rust-toolchain.toml) and shares workspace dependencies in [`Cargo.toml`](Cargo.toml).

Run the full workspace verification gate:

```sh
cargo xtask check
```

For transactional PostgreSQL, storage recovery, and engine interoperability checks, set `GESANG_TEST_DATABASE_URL` and see [the verification guide](docs/verification.md):

```sh
cargo xtask check-sql
cargo xtask test-store
```

## Contributing

Read the [contribution guide](CONTRIBUTING.md), [code of conduct](CODE_OF_CONDUCT.md), and [security policy](SECURITY.md). Public source comments and technical documentation are English; product text is localized.

## License

Licensed under [Apache-2.0](LICENSE).
