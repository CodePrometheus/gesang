-- Make gesang_decisions.node_id nullable so owner-originated Hub decisions
-- (such as global memory ApprovalFreeze cards) do not require a phantom node row.
CREATE TABLE gesang_decisions_new (
    decision_id BLOB NOT NULL PRIMARY KEY,
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    node_id BLOB REFERENCES gesang_nodes(node_id),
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

INSERT INTO gesang_decisions_new (
    decision_id, owner_id, node_id, session_id, external_ref, kind, status,
    title, summary, detail_json, options_json, recommended_option_id,
    allow_free_text, resolution_json, expires_at, created_at, resolved_at
)
SELECT
    decision_id, owner_id, node_id, session_id, external_ref, kind, status,
    title, summary, detail_json, options_json, recommended_option_id,
    allow_free_text, resolution_json, expires_at, created_at, resolved_at
FROM gesang_decisions;

DROP TABLE gesang_decisions;
ALTER TABLE gesang_decisions_new RENAME TO gesang_decisions;

CREATE INDEX gesang_decisions_owner_status ON gesang_decisions(owner_id, status, created_at);
CREATE INDEX gesang_decisions_node_session ON gesang_decisions(owner_id, node_id, session_id, status);

CREATE TABLE gesang_memories (
    memory_id BLOB NOT NULL PRIMARY KEY,
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    category TEXT NOT NULL CHECK (category IN ('rule', 'preference', 'pitfall', 'decision')),
    scope TEXT NOT NULL DEFAULT 'global' CHECK (length(scope) > 0),
    title TEXT NOT NULL CHECK (length(title) > 0),
    body TEXT NOT NULL CHECK (length(body) > 0),
    status TEXT NOT NULL CHECK (status IN ('candidate', 'approved', 'superseded', 'revoked')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    source_node_id BLOB REFERENCES gesang_nodes(node_id),
    source_session_id TEXT,
    supersedes_memory_id BLOB REFERENCES gesang_memories(memory_id),
    decision_id BLOB REFERENCES gesang_decisions(decision_id),
    created_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    updated_at INTEGER NOT NULL DEFAULT (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000),
    approved_at INTEGER,
    revoked_at INTEGER
) STRICT;

CREATE INDEX idx_gesang_memories_owner_status_order
    ON gesang_memories(owner_id, status, created_at, memory_id);

CREATE VIRTUAL TABLE gesang_memories_fts USING fts5(
    title,
    body,
    scope,
    category,
    content='gesang_memories',
    content_rowid='rowid',
    tokenize='unicode61'
);

CREATE TRIGGER gesang_memories_ai AFTER INSERT ON gesang_memories BEGIN
    INSERT INTO gesang_memories_fts(rowid, title, body, scope, category)
    VALUES (new.rowid, new.title, new.body, new.scope, new.category);
END;

CREATE TRIGGER gesang_memories_ad AFTER DELETE ON gesang_memories BEGIN
    INSERT INTO gesang_memories_fts(gesang_memories_fts, rowid, title, body, scope, category)
    VALUES ('delete', old.rowid, old.title, old.body, old.scope, old.category);
END;

CREATE TRIGGER gesang_memories_au AFTER UPDATE ON gesang_memories BEGIN
    INSERT INTO gesang_memories_fts(gesang_memories_fts, rowid, title, body, scope, category)
    VALUES ('delete', old.rowid, old.title, old.body, old.scope, old.category);
    INSERT INTO gesang_memories_fts(rowid, title, body, scope, category)
    VALUES (new.rowid, new.title, new.body, new.scope, new.category);
END;
