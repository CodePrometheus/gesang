CREATE TABLE gesang_service_credentials (
    id BLOB NOT NULL PRIMARY KEY,
    token_hash BLOB NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    binding TEXT NOT NULL CHECK (json_type(binding) = 'object'),
    principal TEXT NOT NULL CHECK (json_type(principal) = 'object'),
    scopes TEXT NOT NULL CHECK (json_type(scopes) = 'array'),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
    expires_at INTEGER NOT NULL,
    revoked_at INTEGER,
    issued_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000)
) STRICT;

CREATE TABLE gesang_sandbox_instances (
    id BLOB NOT NULL PRIMARY KEY REFERENCES gesang_resource_bindings(id),
    endpoint TEXT NOT NULL CHECK (json_type(endpoint) = 'object'),
    profile TEXT NOT NULL CHECK (length(profile) > 0),
    creator TEXT NOT NULL CHECK (json_type(creator) = 'object'),
    launch TEXT NOT NULL CHECK (launch IN ('queued', 'issued', 'allocated', 'starting', 'started', 'failed')),
    physical_id TEXT,
    stop_requested INTEGER NOT NULL DEFAULT 0 CHECK (stop_requested IN (0, 1)),
    removal TEXT NOT NULL DEFAULT 'none' CHECK (removal IN ('none', 'requested', 'issued', 'stopped')),
    stopper TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    updated_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    CHECK ((stop_requested = 1 AND stopper IS NOT NULL) OR (stop_requested = 0 AND stopper IS NULL))
) STRICT;

CREATE TABLE gesang_sandbox_operations (
    resource_id BLOB NOT NULL REFERENCES gesang_sandbox_instances(id),
    request_id BLOB NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('create', 'stop')),
    status TEXT NOT NULL CHECK (status IN ('accepted', 'succeeded', 'failed', 'unknown')),
    problem TEXT,
    caller TEXT NOT NULL CHECK (json_type(caller) = 'object'),
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    updated_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    PRIMARY KEY (resource_id, request_id)
) STRICT;

CREATE INDEX gesang_sandbox_pending ON gesang_sandbox_instances(id)
    WHERE removal IN ('requested', 'issued') OR launch IN ('queued', 'issued', 'allocated', 'starting');
