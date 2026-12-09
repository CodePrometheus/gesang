# Runtime Drivers

Gesang separates execution coordination in `gesang-core` from infrastructure provisioning through the [`InstanceProvider`](../crates/gesang-core/src/host.rs) trait. Every provider must declare its exact [`RuntimeCapabilities`](../crates/gesang-core/src/host.rs) without silent downgrade. When deployment policy specifies [`RequiredCapabilities`](../crates/gesang-core/src/host.rs), the kernel validates the provider fail-closed before planning or allocating any instance.

`gesang-services` includes two official default drivers:

- `LocalRuntimeProvider`: single-node process and container isolation via `docker`, `podman`, or Linux `bwrap` (`ContainerCliExecutor`), with an injectable `LocalExecutor` trait for custom local backends.
- `KubernetesRuntimeProvider`: cluster-native pod and `ReadWriteOncePod` PVC orchestration over the Kubernetes REST API (`reqwest` + `rustls`), supporting Native Linux, gVisor, Kata MicroVM, and Nitro Sandbox runtime classes.

## Capability Matrix

| Driver / Class | `IsolationLevel` | `survives_controller_restart` | `FencingCapability` | `supports_scale_to_zero` | Notes |
| --- | --- | --- | --- | --- | --- |
| `LocalRuntimeProvider` | `ProcessNamespace` | `true` | `ProcessTermination` | `true` | Preserves workspace volume across `stop` |
| `KubernetesRuntimeClass::NativeLinux` | `ProcessNamespace` | `true` | `ProcessTermination`, `StorageRevocation` | `true` | Optional `runtimeClassName` and `hostUsers: false` |
| `KubernetesRuntimeClass::GVisor` | `UserSpaceKernel` | `false` | `ProcessTermination`, `StorageRevocation` | `true` | Sentry procfs lacks nested `NSpid` mappings |
| `KubernetesRuntimeClass::KataMicroVm` | `HardwareMicroVm` | `true` | `ProcessTermination`, `StorageRevocation` | `true` | Requires non-empty `runtimeClassName` |
| `KubernetesRuntimeClass::NitroSandbox` | `HardwareMicroVm` | `true` | `ProcessTermination`, `StorageRevocation` | `true` | Requires non-empty `runtimeClassName` |

> **Why `GVisor` declares `survives_controller_restart: false`:** gVisor's user-space Sentry kernel does not expose nested `NSpid` procfs state required to reattach to an already-admitted runtime after a controller restart. Rather than masking this limitation, `KubernetesRuntimeProvider` declares `survives_controller_restart: false` so any policy setting `requiresControllerRestartSurvival: true` fails closed before `plan` or `allocate` is called.

## `LocalRuntimeProvider`

`LocalRuntimeProvider` targets single-host deployments and development environments:

- **Executors:** `ContainerCliExecutor` supports `LocalExecutorKind::Docker`, `LocalExecutorKind::Podman`, and `LocalExecutorKind::Bubblewrap` (`bwrap`). Hosts can also supply a custom `Arc<dyn LocalExecutor>` implementation.
- **Single-writer fencing:** Before `allocate` creates a new runtime when `claim.previous` is present, it observes the prior instance and requires `LocalInstanceState::Stopped`. Any live instance, `Unknown` state, or observation failure returns `Error::FencingRequired`.
- **Scale-to-zero:** `stop` terminates and removes only the compute container or process while preserving the persistent workspace volume (`gesang-ws-<agent-id>` or `claim.placement`). Subsequent wakes allocate a new generation against the same volume.
- **Retention and retirement:** `retain_until` records host retention deadlines for live instances, and `retire` stops and verifies termination of all instances up to `retirement.generation`.

## `KubernetesRuntimeProvider`

`KubernetesRuntimeProvider` communicates directly with the Kubernetes API server using a ServiceAccount Bearer token and an optional PEM CA bundle (`rustls` with `ring` and no redirects or implicit transport retries).

- **Immutable Pod identity:** Pods are named `gesang-<runtime-id>` and labeled with `gesang.dev/agent-id`, `gesang.dev/generation`, `gesang.dev/runtime-id`, and `gesang.dev/purpose: execution`. Both `activate` and `observe` verify these labels and reject identity drift.
- **Persistent workspace (`ReadWriteOncePod`):** `allocate` ensures a `ReadWriteOncePod` PVC (`gesang-ws-<agent-id>` or `claim.placement`) exists before creating the Pod. `stop` deletes only the Pod while keeping the PVC intact for scale-to-zero and fast re-hydration.
- **Fail-closed fencing:** Before `allocate` creates a replacement Pod when `claim.previous` is present, it verifies that the prior Pod is absent (`404`), in a terminal phase (`Succeeded` or `Failed`), or that its `VolumeAttachment` reports `attached: false` (`PreviousWriter::StorageRevoked`). If the prior Pod is still running without storage revocation, or if the API server returns `5xx` or a transport error, `allocate` returns `Error::FencingRequired`.
- **Observation safety:** Only an explicit `404` or terminal phase (`Succeeded` / `Failed`) maps to `InstanceObservation::Stopped`. Any `5xx`, authorization failure, label mismatch, or transport error maps to `InstanceObservation::Unknown` so recovery never treats an unreadable API response as a stopped writer.

## Implementing a Custom `InstanceProvider`

Hosts that integrate with a proprietary scheduler or micro-VM control plane should implement `gesang_core::InstanceProvider` directly:

1. Return accurate `RuntimeCapabilities` from `capabilities()`; never leave `fencing` empty and never claim `survives_controller_restart: true` unless reattachment is verified.
2. Persist or verify immutable runtime identity (`runtime_id`, `agent_id`, `generation`) in infrastructure metadata so `observe` and `activate` cannot confuse generations.
3. Verify independent termination or storage revocation before `allocate` returns `Admission`.
4. Never infer `InstanceObservation::Stopped` from timeouts, `5xx` responses, or unreadable control-plane state.
