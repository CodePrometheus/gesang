-- Wave 1 & 2: Server-driven runtime configuration store (Node policy, MCP overrides, UI bootstrap).

CREATE TABLE IF NOT EXISTS runtime_configs (
    config_key TEXT PRIMARY KEY,
    revision INTEGER NOT NULL DEFAULT 1,
    payload_json TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
