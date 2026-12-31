-- Generalize remote session adapter identifiers to vendor-neutral capability names
-- and add an optional runtime column while preserving full backward compatibility.

CREATE TABLE gesang_remote_sessions_v2 (
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    node_id BLOB NOT NULL REFERENCES gesang_nodes(node_id),
    session_id TEXT NOT NULL CHECK (length(session_id) > 0),
    adapter TEXT NOT NULL CHECK (
        adapter IN (
            'workspace_chat',
            'terminal_session',
            'cli_agent',
            'cloud_sandbox',
            'orca_chat',
            'orca_terminal',
            'claude_linux',
            'cloud_chopin'
        )
    ),
    runtime TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    workspace TEXT NOT NULL,
    branch TEXT,
    status TEXT NOT NULL CHECK (status IN ('working', 'needs_decision', 'idle', 'done', 'failed')),
    last_message_preview TEXT,
    metadata_json TEXT NOT NULL DEFAULT '{}' CHECK (json_type(metadata_json) = 'object'),
    updated_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    PRIMARY KEY (owner_id, node_id, session_id)
) STRICT;

INSERT INTO gesang_remote_sessions_v2 (
    owner_id,
    node_id,
    session_id,
    adapter,
    runtime,
    title,
    workspace,
    branch,
    status,
    last_message_preview,
    metadata_json,
    updated_at
)
SELECT
    owner_id,
    node_id,
    session_id,
    CASE adapter
        WHEN 'orca_chat' THEN 'workspace_chat'
        WHEN 'orca_terminal' THEN 'terminal_session'
        WHEN 'claude_linux' THEN 'cli_agent'
        WHEN 'cloud_chopin' THEN 'cloud_sandbox'
        ELSE adapter
    END,
    CASE adapter
        WHEN 'orca_chat' THEN 'orca'
        WHEN 'orca_terminal' THEN 'orca'
        WHEN 'claude_linux' THEN 'claude'
        ELSE ''
    END,
    title,
    workspace,
    branch,
    status,
    last_message_preview,
    metadata_json,
    updated_at
FROM gesang_remote_sessions;

DROP TABLE gesang_remote_sessions;

ALTER TABLE gesang_remote_sessions_v2 RENAME TO gesang_remote_sessions;

CREATE INDEX gesang_remote_sessions_owner_status ON gesang_remote_sessions(owner_id, status, updated_at);
