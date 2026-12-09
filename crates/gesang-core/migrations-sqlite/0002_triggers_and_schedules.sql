ALTER TABLE gesang_agents
    ADD COLUMN idle_since INTEGER;

CREATE TABLE gesang_schedules (
    id BLOB NOT NULL PRIMARY KEY,
    agent_id BLOB NOT NULL REFERENCES gesang_agents(id),
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    name TEXT NOT NULL CHECK (length(name) > 0),
    spec TEXT NOT NULL,
    command_authorization TEXT NOT NULL,
    payload TEXT NOT NULL,
    authority TEXT NOT NULL CHECK (authority IN ('owner', 'grant')),
    scopes TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    next_fire_at INTEGER NOT NULL,
    last_fired_at INTEGER,
    last_request_id BLOB,
    fire_count INTEGER NOT NULL DEFAULT 0 CHECK (fire_count >= 0),
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    updated_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    UNIQUE (agent_id, name)
) STRICT;
CREATE INDEX gesang_schedules_due ON gesang_schedules(next_fire_at) WHERE enabled = 1;

CREATE TABLE gesang_webhook_triggers (
    id BLOB NOT NULL PRIMARY KEY,
    agent_id BLOB NOT NULL REFERENCES gesang_agents(id),
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    name TEXT NOT NULL CHECK (length(name) > 0),
    sealed_secret BLOB NOT NULL,
    filter TEXT NOT NULL,
    command_authorization TEXT NOT NULL,
    payload TEXT NOT NULL,
    authority TEXT NOT NULL CHECK (authority IN ('owner', 'grant')),
    scopes TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    updated_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    UNIQUE (agent_id, name)
) STRICT;
