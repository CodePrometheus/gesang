-- Wave V1-4 Clade autonomy flywheel: async jobs, quick ideas, and transcript scan cursors.

CREATE TABLE IF NOT EXISTS gesang_autonomy_jobs (
    job_id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    node_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('review_council', 'idea_triage', 'idea_batch_execute', 'transcript_distill')),
    status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'completed', 'failed', 'awaiting_decision')),
    target_ref TEXT,
    payload_json TEXT NOT NULL,
    result_summary TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_autonomy_jobs_owner_status
    ON gesang_autonomy_jobs (owner_id, status, created_at);

CREATE TABLE IF NOT EXISTS gesang_quick_ideas (
    idea_id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    raw_text TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('inbox', 'triaging', 'queued_small', 'dispatched', 'done', 'archived')),
    repo_hint TEXT,
    category TEXT CHECK (category IS NULL OR category IN ('bug', 'feature', 'refactor', 'docs')),
    size_bucket TEXT CHECK (size_bucket IS NULL OR size_bucket IN ('small', 'large')),
    batch_id TEXT,
    lineage_doc_id TEXT,
    session_id TEXT,
    proof_summary TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_quick_ideas_owner_status
    ON gesang_quick_ideas (owner_id, status, created_at DESC);

CREATE TABLE IF NOT EXISTS gesang_node_scan_cursors (
    node_id TEXT NOT NULL,
    source_key TEXT NOT NULL,
    byte_offset INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (node_id, source_key)
);
