-- Bi-temporal validity columns for global memory entries.
ALTER TABLE gesang_memories ADD COLUMN valid_at INTEGER;
ALTER TABLE gesang_memories ADD COLUMN invalid_at INTEGER;

UPDATE gesang_memories
SET valid_at = COALESCE(approved_at, created_at)
WHERE valid_at IS NULL;

UPDATE gesang_memories
SET invalid_at = COALESCE(revoked_at, updated_at)
WHERE status IN ('superseded', 'revoked') AND invalid_at IS NULL;

-- Upstream-to-downstream lineage document DAG with hard drift detection.
CREATE TABLE gesang_lineage_docs (
    doc_id BLOB NOT NULL PRIMARY KEY,
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    parent_doc_id BLOB REFERENCES gesang_lineage_docs(doc_id),
    parent_pinned_revision INTEGER,
    kind TEXT NOT NULL CHECK (kind IN ('idea', 'spec', 'plan', 'pr')),
    slug TEXT NOT NULL CHECK (length(slug) > 0),
    title TEXT NOT NULL CHECK (length(title) > 0),
    body_markdown TEXT NOT NULL CHECK (length(body_markdown) > 0),
    status TEXT NOT NULL CHECK (status IN ('draft', 'frozen', 'superseded', 'archived')),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    content_sha256 TEXT NOT NULL CHECK (length(content_sha256) = 64),
    decision_id BLOB REFERENCES gesang_decisions(decision_id),
    valid_at INTEGER NOT NULL,
    invalid_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    frozen_at INTEGER,
    UNIQUE (owner_id, slug)
) STRICT;

CREATE INDEX idx_gesang_lineage_docs_owner_parent
    ON gesang_lineage_docs(owner_id, parent_doc_id);

CREATE INDEX idx_gesang_lineage_docs_owner_status
    ON gesang_lineage_docs(owner_id, status, updated_at);

-- Audit and watermark log for automatic cross-node decision distillation runs.
CREATE TABLE gesang_rsi_runs (
    run_id BLOB NOT NULL PRIMARY KEY,
    owner_id BLOB NOT NULL REFERENCES gesang_owners(id),
    watermark_micros INTEGER NOT NULL,
    decisions_scanned INTEGER NOT NULL,
    candidates_proposed INTEGER NOT NULL,
    skipped_duplicates INTEGER NOT NULL,
    trigger_kind TEXT NOT NULL CHECK (trigger_kind IN ('scheduled', 'manual')),
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX idx_gesang_rsi_runs_owner_created
    ON gesang_rsi_runs(owner_id, created_at DESC);
