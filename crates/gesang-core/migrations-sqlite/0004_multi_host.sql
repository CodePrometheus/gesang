CREATE TABLE gesang_node_enrollments (
    enrollment_id BLOB NOT NULL PRIMARY KEY,
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    token_hash BLOB NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    suggested_name TEXT NOT NULL CHECK (length(suggested_name) > 0),
    tags_json TEXT NOT NULL CHECK (json_type(tags_json) = 'array'),
    expires_at INTEGER NOT NULL,
    consumed_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000)
) STRICT;

CREATE INDEX gesang_node_enrollments_owner ON gesang_node_enrollments(owner_id, created_at);

CREATE TABLE gesang_nodes (
    node_id BLOB NOT NULL PRIMARY KEY,
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    name TEXT NOT NULL CHECK (length(name) > 0),
    os TEXT NOT NULL CHECK (os IN ('macos', 'linux')),
    token_hash BLOB NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    tags_json TEXT NOT NULL CHECK (json_type(tags_json) = 'array'),
    capabilities_json TEXT NOT NULL CHECK (json_type(capabilities_json) = 'array'),
    version TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL CHECK (status IN ('online', 'offline')),
    last_seen_at INTEGER,
    revoked_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000)
) STRICT;

CREATE INDEX gesang_nodes_owner ON gesang_nodes(owner_id, created_at);

CREATE TABLE gesang_remote_sessions (
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    node_id BLOB NOT NULL REFERENCES gesang_nodes(node_id),
    session_id TEXT NOT NULL CHECK (length(session_id) > 0),
    adapter TEXT NOT NULL CHECK (adapter IN ('orca_chat', 'orca_terminal', 'claude_linux', 'cloud_chopin')),
    title TEXT NOT NULL,
    workspace TEXT NOT NULL,
    branch TEXT,
    status TEXT NOT NULL CHECK (status IN ('working', 'needs_decision', 'idle', 'done', 'failed')),
    last_message_preview TEXT,
    metadata_json TEXT NOT NULL DEFAULT '{}' CHECK (json_type(metadata_json) = 'object'),
    updated_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    PRIMARY KEY (owner_id, node_id, session_id)
) STRICT;

CREATE INDEX gesang_remote_sessions_owner_status ON gesang_remote_sessions(owner_id, status, updated_at);

CREATE TABLE gesang_decisions (
    decision_id BLOB NOT NULL PRIMARY KEY,
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    node_id BLOB NOT NULL REFERENCES gesang_nodes(node_id),
    session_id TEXT NOT NULL CHECK (length(session_id) > 0),
    external_ref TEXT NOT NULL CHECK (length(external_ref) > 0),
    kind TEXT NOT NULL CHECK (kind IN ('tool_permission', 'choice', 'freeform', 'approval_freeze')),
    status TEXT NOT NULL CHECK (status IN ('pending', 'resolved', 'expired', 'superseded', 'canceled')),
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    detail_json TEXT NOT NULL DEFAULT '{}' CHECK (json_type(detail_json) = 'object'),
    options_json TEXT NOT NULL DEFAULT '[]' CHECK (json_type(options_json) = 'array'),
    recommended_option_id TEXT,
    allow_free_text INTEGER NOT NULL DEFAULT 0 CHECK (allow_free_text IN (0, 1)),
    resolution_json TEXT,
    expires_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    resolved_at INTEGER,
    UNIQUE (owner_id, node_id, external_ref)
) STRICT;

CREATE INDEX gesang_decisions_owner_status ON gesang_decisions(owner_id, status, created_at);
CREATE INDEX gesang_decisions_node_session ON gesang_decisions(owner_id, node_id, session_id, status);

CREATE TABLE gesang_node_commands (
    command_id BLOB NOT NULL PRIMARY KEY,
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    node_id BLOB NOT NULL REFERENCES gesang_nodes(node_id),
    session_id TEXT,
    request_id BLOB NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('send_message', 'spawn_session', 'fetch_messages', 'resolve_decision')),
    payload_json TEXT NOT NULL CHECK (json_type(payload_json) = 'object'),
    status TEXT NOT NULL CHECK (status IN ('pending', 'dispatched', 'completed', 'failed')),
    result_json TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    completed_at INTEGER,
    UNIQUE (owner_id, request_id)
) STRICT;

CREATE INDEX gesang_node_commands_node_status ON gesang_node_commands(owner_id, node_id, status, created_at);
