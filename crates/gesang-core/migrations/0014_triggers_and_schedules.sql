ALTER TABLE gesang_agents
    ADD COLUMN idle_since timestamptz;

CREATE TABLE gesang_schedules (
    id uuid PRIMARY KEY,
    agent_id uuid NOT NULL REFERENCES gesang_agents(id),
    owner_id uuid NOT NULL REFERENCES gesang_owners(id),
    name text NOT NULL CHECK (length(name) > 0),
    spec jsonb NOT NULL,
    command_authorization jsonb NOT NULL,
    payload jsonb NOT NULL,
    authority text NOT NULL CHECK (authority IN ('owner', 'grant')),
    scopes jsonb NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    next_fire_at timestamptz NOT NULL,
    last_fired_at timestamptz,
    last_request_id uuid,
    fire_count bigint NOT NULL DEFAULT 0 CHECK (fire_count >= 0),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (agent_id, name)
);
CREATE INDEX gesang_schedules_due ON gesang_schedules(next_fire_at) WHERE enabled = true;

CREATE TABLE gesang_webhook_triggers (
    id uuid PRIMARY KEY,
    agent_id uuid NOT NULL REFERENCES gesang_agents(id),
    owner_id uuid NOT NULL REFERENCES gesang_owners(id),
    name text NOT NULL CHECK (length(name) > 0),
    sealed_secret bytea NOT NULL,
    filter jsonb NOT NULL,
    command_authorization jsonb NOT NULL,
    payload jsonb NOT NULL,
    authority text NOT NULL CHECK (authority IN ('owner', 'grant')),
    scopes jsonb NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (agent_id, name)
);
