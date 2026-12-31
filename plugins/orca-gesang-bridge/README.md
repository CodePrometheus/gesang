# orca-gesang-bridge

Thin trusted-worker plugin that forwards Orca `agent.status.changed` events to a local
`gesang-node` loopback hook server (`http://127.0.0.1:<port>/hook/orca/status`).

## Development Load

1. Start `gesang-node run` so it writes `~/.local/state/gesang-node/hook-endpoint.json` (`0600`).
2. Load this directory (`plugins/orca-gesang-bridge`) in Orca as a local plugin.
3. The plugin reads `hook-endpoint.json` on each status event and sends a 1-second timeout POST
   authenticated with `X-Gesang-Hook-Token`. If `gesang-node` is not running, events are silently
   ignored.

## Security

- Loopback-only (`127.0.0.1`), authenticated with the random per-daemon `X-Gesang-Hook-Token`.
- Requests only `agent:read` and `workspace:read` capabilities.
