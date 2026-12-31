-- Clade-inspired section-level lineage revision history and mid-task drift leases.

CREATE TABLE IF NOT EXISTS gesang_lineage_revisions (
    owner_id TEXT NOT NULL,
    doc_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    body_markdown TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    summary TEXT,
    actor TEXT NOT NULL DEFAULT 'owner',
    created_at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, doc_id, revision)
);

CREATE TABLE IF NOT EXISTS gesang_lineage_session_leases (
    owner_id TEXT NOT NULL,
    session_key TEXT NOT NULL,
    doc_id TEXT NOT NULL,
    acked_revision INTEGER NOT NULL,
    parent_doc_id TEXT,
    parent_revision_at_read INTEGER,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, session_key, doc_id)
);

CREATE INDEX IF NOT EXISTS idx_lineage_session_leases_doc
    ON gesang_lineage_session_leases (owner_id, doc_id);
