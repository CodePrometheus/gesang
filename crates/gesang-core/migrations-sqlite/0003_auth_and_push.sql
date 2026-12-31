CREATE TABLE gesang_invites (
    id BLOB NOT NULL PRIMARY KEY,
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    code_hash BLOB NOT NULL UNIQUE CHECK (length(code_hash) = 32),
    scopes TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    consumed_at INTEGER
) STRICT;

CREATE INDEX gesang_invites_owner ON gesang_invites(owner_id, created_at);

CREATE TABLE gesang_oauth_codes (
    id BLOB NOT NULL PRIMARY KEY,
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    code_hash BLOB NOT NULL UNIQUE CHECK (length(code_hash) = 32),
    client_id TEXT NOT NULL CHECK (length(client_id) > 0),
    redirect_uri TEXT NOT NULL CHECK (length(redirect_uri) > 0),
    code_challenge TEXT NOT NULL CHECK (length(code_challenge) > 0),
    code_challenge_method TEXT NOT NULL CHECK (code_challenge_method = 'S256'),
    scopes TEXT NOT NULL,
    device_name TEXT NOT NULL CHECK (length(device_name) > 0),
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    consumed_at INTEGER
) STRICT;

CREATE TABLE gesang_devices (
    id BLOB NOT NULL PRIMARY KEY,
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    name TEXT NOT NULL CHECK (length(name) > 0),
    scopes TEXT NOT NULL,
    access_token_hash BLOB NOT NULL UNIQUE CHECK (length(access_token_hash) = 32),
    refresh_token_hash BLOB NOT NULL UNIQUE CHECK (length(refresh_token_hash) = 32),
    access_expires_at INTEGER NOT NULL,
    refresh_expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    last_used_at INTEGER,
    revoked_at INTEGER
) STRICT;

CREATE INDEX gesang_devices_owner ON gesang_devices(owner_id, created_at);

CREATE TABLE gesang_device_push_targets (
    device_id BLOB NOT NULL PRIMARY KEY REFERENCES gesang_devices(id),
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    provider TEXT NOT NULL CHECK (provider IN ('unified_push', 'fcm')),
    project_id TEXT NOT NULL,
    target_json TEXT NOT NULL CHECK (json_type(target_json) = 'object'),
    status TEXT NOT NULL CHECK (status IN ('registered', 'revoked')),
    updated_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000)
) STRICT;

CREATE INDEX gesang_device_push_owner ON gesang_device_push_targets(owner_id, status);
