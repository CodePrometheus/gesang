-- Additive biometric, master password, challenge, and step-up verification tables.
-- Existing owner API tokens and node tokens continue to work unchanged.

CREATE TABLE IF NOT EXISTS gesang_owner_credentials (
    owner_id TEXT PRIMARY KEY NOT NULL,
    password_hash TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS gesang_auth_rate_limits (
    scope_key TEXT PRIMARY KEY NOT NULL,
    failures INTEGER NOT NULL,
    locked_until INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS gesang_webauthn_credentials (
    credential_id TEXT PRIMARY KEY NOT NULL,
    owner_id TEXT NOT NULL,
    name TEXT NOT NULL,
    passkey_json TEXT NOT NULL,
    aaguid TEXT,
    transports_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER
);

CREATE INDEX IF NOT EXISTS idx_gesang_webauthn_owner
    ON gesang_webauthn_credentials (owner_id, created_at);

CREATE TABLE IF NOT EXISTS gesang_android_biometric_keys (
    key_id TEXT PRIMARY KEY NOT NULL,
    owner_id TEXT NOT NULL,
    device_name TEXT NOT NULL,
    public_key_spki_b64 TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER
);

CREATE INDEX IF NOT EXISTS idx_gesang_android_keys_owner
    ON gesang_android_biometric_keys (owner_id, created_at);

CREATE TABLE IF NOT EXISTS gesang_auth_challenges (
    challenge_id TEXT PRIMARY KEY NOT NULL,
    owner_id TEXT,
    purpose TEXT NOT NULL,
    action_scope TEXT,
    state_json TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    consumed_at INTEGER
);

CREATE INDEX IF NOT EXISTS idx_gesang_auth_challenges_expires
    ON gesang_auth_challenges (expires_at);

CREATE TABLE IF NOT EXISTS gesang_step_up_receipts (
    receipt_id TEXT PRIMARY KEY NOT NULL,
    owner_id TEXT NOT NULL,
    action_scope TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    consumed_at INTEGER
);

CREATE INDEX IF NOT EXISTS idx_gesang_step_up_owner
    ON gesang_step_up_receipts (owner_id, expires_at);
