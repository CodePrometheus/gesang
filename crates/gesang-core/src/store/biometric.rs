//! SQLite persistence for Argon2id master password, rate limiting, WebAuthn passkeys,
//! no-GMS Android hardware Keystore P-256 keys, one-time auth challenges, and step-up receipts.

use argon2::{
    Algorithm, Argon2, Params, Version,
    password_hash::{PasswordHasher as _, PasswordVerifier as _, phc::PasswordHash},
};
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::{
    Error, Owner, Result, Store,
    store::database::{Row, query},
};

/// Default TTL for WebAuthn / Android auth challenges (5 minutes).
pub const DEFAULT_CHALLENGE_TTL: SignedDuration = SignedDuration::from_secs(5 * 60);

/// Default TTL for single-use high-risk step-up receipts (120 seconds).
pub const DEFAULT_STEP_UP_TTL: SignedDuration = SignedDuration::from_secs(120);

/// Maximum consecutive failed password attempts before exponential backoff lockout engages.
pub const RATE_LIMIT_THRESHOLD: i64 = 5;

/// Stored WebAuthn passkey record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredWebauthnCredential {
    /// Base64url-encoded WebAuthn credential identifier.
    pub credential_id: String,
    /// Owning user identifier.
    pub owner_id: Uuid,
    /// Human-readable label (for example `"MacBook Touch ID"`).
    pub name: String,
    /// Serialized `webauthn_rs::prelude::Passkey` JSON.
    pub passkey_json: String,
    /// Optional authenticator AAGUID.
    pub aaguid: Option<String>,
    /// JSON array of transport hints.
    pub transports_json: String,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Most recent successful authentication timestamp.
    pub last_used_at: Option<Timestamp>,
}

/// Stored Android hardware Keystore ECDSA P-256 public key record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredAndroidKey {
    /// Stable key identifier.
    pub key_id: String,
    /// Owning user identifier.
    pub owner_id: Uuid,
    /// Human-readable device label.
    pub device_name: String,
    /// Base64-encoded SubjectPublicKeyInfo (DER) for EC P-256.
    pub public_key_spki_b64: String,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Most recent successful authentication timestamp.
    pub last_used_at: Option<Timestamp>,
}

/// Persisted one-time challenge consumed atomically on verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredAuthChallenge {
    /// Challenge identifier.
    pub challenge_id: String,
    /// Optional bound owner identifier (empty for discoverable login).
    pub owner_id: Option<Uuid>,
    /// Purpose (`webauthn_reg`, `webauthn_login`, `webauthn_reauth`, `android_login`, `android_reauth`).
    pub purpose: String,
    /// Optional bound high-risk action scope.
    pub action_scope: Option<String>,
    /// Serialized challenge state JSON.
    pub state_json: String,
    /// Expiration timestamp.
    pub expires_at: Timestamp,
}

/// Builds the OWASP-recommended Argon2id instance (`m=19456 KiB, t=2, p=1`).
fn argon2id() -> Result<Argon2<'static>> {
    let params = Params::new(19_456, 2, 1, None).map_err(|_| Error::InvalidMetadata)?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

/// Hashes a plaintext master password with a fresh random salt using Argon2id.
pub fn hash_master_password(password: &str) -> Result<String> {
    if password.len() < 8 {
        return Err(Error::InvalidCommand(
            "master password must be at least 8 characters".into(),
        ));
    }
    let mut salt_bytes = [0u8; 16];
    getrandom::fill(&mut salt_bytes).map_err(|_| Error::InvalidMetadata)?;
    let hash = argon2id()?
        .hash_password(password.as_bytes())
        .map_err(|_| Error::InvalidMetadata)?;
    Ok(hash.to_string())
}

/// Verifies a plaintext master password against a stored Argon2id PHC string.
pub fn verify_master_password_phc(password: &str, phc_hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc_hash) else {
        return false;
    };
    let Ok(argon2) = argon2id() else {
        return false;
    };
    argon2.verify_password(password.as_bytes(), &parsed).is_ok()
}

fn timestamp_micros(ts: Timestamp) -> i64 {
    ts.as_nanosecond().div_euclid(1_000) as i64
}

impl Store {
    /// Returns the sole owner record bound in this standalone hub, if any.
    pub async fn primary_owner(&self) -> Result<Option<Owner>> {
        let row = query(
            self.database.executor(),
            "SELECT id FROM gesang_owners ORDER BY rowid ASC LIMIT 1",
        )
        .fetch_optional()
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(Owner {
            id: row.try_get("id")?,
        }))
    }

    /// Returns whether the owner has a configured Argon2id master password.
    pub async fn has_master_password(&self, owner_id: Uuid) -> Result<bool> {
        let count: i64 = query(
            self.database.executor(),
            "SELECT COUNT(*) AS cnt FROM gesang_owner_credentials WHERE owner_id = $1",
        )
        .bind(owner_id)
        .fetch_one()
        .await?
        .try_get("cnt")?;
        Ok(count > 0)
    }

    /// Sets or rotates the owner's Argon2id master password hash.
    pub async fn set_master_password(&self, owner_id: Uuid, password_hash: &str) -> Result<()> {
        let now = timestamp_micros(Timestamp::now());
        query(
            self.database.executor(),
            "INSERT INTO gesang_owner_credentials (owner_id, password_hash, updated_at) \
             VALUES ($1, $2, $3) \
             ON CONFLICT(owner_id) DO UPDATE SET password_hash = excluded.password_hash, updated_at = excluded.updated_at",
        )
        .bind(owner_id)
        .bind(password_hash)
        .bind(now)
        .execute()
        .await?;
        Ok(())
    }

    /// Verifies `password` against `owner_id`'s stored Argon2id hash.
    pub async fn verify_owner_password(&self, owner_id: Uuid, password: &str) -> Result<bool> {
        let row = query(
            self.database.executor(),
            "SELECT password_hash FROM gesang_owner_credentials WHERE owner_id = $1",
        )
        .bind(owner_id)
        .fetch_optional()
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let phc: String = row.try_get("password_hash")?;
        Ok(verify_master_password_phc(password, &phc))
    }

    /// Checks whether `scope_key` is currently locked out by rate limiting.
    pub async fn is_auth_rate_limited(&self, scope_key: &str) -> Result<Option<i64>> {
        let now = timestamp_micros(Timestamp::now());
        let row = query(
            self.database.executor(),
            "SELECT locked_until FROM gesang_auth_rate_limits WHERE scope_key = $1",
        )
        .bind(scope_key)
        .fetch_optional()
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let locked_until: i64 = row.try_get("locked_until")?;
        if locked_until > now {
            let retry_after_secs = ((locked_until - now) / 1_000_000).max(1);
            Ok(Some(retry_after_secs))
        } else {
            Ok(None)
        }
    }

    /// Records a failed auth attempt and applies exponential lockout after 5 failures.
    pub async fn record_auth_failure(&self, scope_key: &str) -> Result<()> {
        let now = timestamp_micros(Timestamp::now());
        let mut tx = self.database.begin().await?;
        let prev = query(
            tx.executor(),
            "SELECT failures FROM gesang_auth_rate_limits WHERE scope_key = $1",
        )
        .bind(scope_key)
        .fetch_optional()
        .await?;
        let failures = prev
            .and_then(|r| r.try_get::<i64, _>("failures").ok())
            .unwrap_or(0)
            .saturating_add(1);
        let locked_until = if failures >= RATE_LIMIT_THRESHOLD {
            let exponent = (failures - RATE_LIMIT_THRESHOLD).min(6) as u32;
            let lock_secs = 30i64.saturating_mul(1i64 << exponent).min(3600);
            now.saturating_add(lock_secs.saturating_mul(1_000_000))
        } else {
            0
        };
        query(
            tx.executor(),
            "INSERT INTO gesang_auth_rate_limits (scope_key, failures, locked_until, updated_at) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT(scope_key) DO UPDATE SET \
               failures = excluded.failures, \
               locked_until = excluded.locked_until, \
               updated_at = excluded.updated_at",
        )
        .bind(scope_key)
        .bind(failures)
        .bind(locked_until)
        .bind(now)
        .execute()
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Clears rate-limit state after a successful authentication.
    pub async fn clear_auth_failures(&self, scope_key: &str) -> Result<()> {
        query(
            self.database.executor(),
            "DELETE FROM gesang_auth_rate_limits WHERE scope_key = $1",
        )
        .bind(scope_key)
        .execute()
        .await?;
        Ok(())
    }

    /// Stores a newly registered WebAuthn passkey credential.
    pub async fn save_webauthn_credential(
        &self,
        owner_id: Uuid,
        credential_id: &str,
        name: &str,
        passkey_json: &str,
        aaguid: Option<&str>,
        transports_json: &str,
    ) -> Result<()> {
        let now = timestamp_micros(Timestamp::now());
        query(
            self.database.executor(),
            "INSERT INTO gesang_webauthn_credentials \
             (credential_id, owner_id, name, passkey_json, aaguid, transports_json, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(credential_id)
        .bind(owner_id)
        .bind(name.trim())
        .bind(passkey_json)
        .bind(aaguid)
        .bind(transports_json)
        .bind(now)
        .execute()
        .await?;
        Ok(())
    }

    /// Updates a WebAuthn passkey's serialized state (signature counter) and `last_used_at`.
    pub async fn update_webauthn_credential_use(
        &self,
        credential_id: &str,
        passkey_json: &str,
    ) -> Result<()> {
        let now = timestamp_micros(Timestamp::now());
        query(
            self.database.executor(),
            "UPDATE gesang_webauthn_credentials \
             SET passkey_json = $1, last_used_at = $2 \
             WHERE credential_id = $3",
        )
        .bind(passkey_json)
        .bind(now)
        .bind(credential_id)
        .execute()
        .await?;
        Ok(())
    }

    /// Lists all WebAuthn passkeys enrolled for `owner_id`.
    pub async fn list_webauthn_credentials(
        &self,
        owner_id: Uuid,
    ) -> Result<Vec<StoredWebauthnCredential>> {
        let rows = query(
            self.database.executor(),
            "SELECT credential_id, owner_id, name, passkey_json, aaguid, transports_json, \
                    created_at, last_used_at \
             FROM gesang_webauthn_credentials WHERE owner_id = $1 ORDER BY created_at ASC",
        )
        .bind(owner_id)
        .fetch_all()
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(read_webauthn_cred(&row)?);
        }
        Ok(out)
    }

    /// Fetches a single WebAuthn passkey by `credential_id`.
    pub async fn get_webauthn_credential(
        &self,
        credential_id: &str,
    ) -> Result<Option<StoredWebauthnCredential>> {
        let row = query(
            self.database.executor(),
            "SELECT credential_id, owner_id, name, passkey_json, aaguid, transports_json, \
                    created_at, last_used_at \
             FROM gesang_webauthn_credentials WHERE credential_id = $1",
        )
        .bind(credential_id)
        .fetch_optional()
        .await?;
        row.map(|r| read_webauthn_cred(&r)).transpose()
    }

    /// Deletes a WebAuthn passkey belonging to `owner_id`.
    pub async fn delete_webauthn_credential(
        &self,
        owner_id: Uuid,
        credential_id: &str,
    ) -> Result<bool> {
        let affected = query(
            self.database.executor(),
            "DELETE FROM gesang_webauthn_credentials WHERE owner_id = $1 AND credential_id = $2",
        )
        .bind(owner_id)
        .bind(credential_id)
        .execute()
        .await?;
        Ok(affected > 0)
    }

    /// Registers a hardware-backed Android ECDSA P-256 public key.
    pub async fn register_android_key(
        &self,
        owner_id: Uuid,
        device_name: &str,
        public_key_spki_b64: &str,
    ) -> Result<StoredAndroidKey> {
        let key_id = Uuid::new_v4().to_string();
        let now = Timestamp::now();
        let now_micros = timestamp_micros(now);
        query(
            self.database.executor(),
            "INSERT INTO gesang_android_biometric_keys \
             (key_id, owner_id, device_name, public_key_spki_b64, created_at) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&key_id)
        .bind(owner_id)
        .bind(device_name.trim())
        .bind(public_key_spki_b64.trim())
        .bind(now_micros)
        .execute()
        .await?;
        Ok(StoredAndroidKey {
            key_id,
            owner_id,
            device_name: device_name.trim().to_owned(),
            public_key_spki_b64: public_key_spki_b64.trim().to_owned(),
            created_at: now,
            last_used_at: None,
        })
    }

    /// Lists all Android biometric keys enrolled for `owner_id`.
    pub async fn list_android_keys(&self, owner_id: Uuid) -> Result<Vec<StoredAndroidKey>> {
        let rows = query(
            self.database.executor(),
            "SELECT key_id, owner_id, device_name, public_key_spki_b64, created_at, last_used_at \
             FROM gesang_android_biometric_keys WHERE owner_id = $1 ORDER BY created_at ASC",
        )
        .bind(owner_id)
        .fetch_all()
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(read_android_key(&row)?);
        }
        Ok(out)
    }

    /// Fetches a single Android biometric key by `key_id`.
    pub async fn get_android_key(&self, key_id: &str) -> Result<Option<StoredAndroidKey>> {
        let row = query(
            self.database.executor(),
            "SELECT key_id, owner_id, device_name, public_key_spki_b64, created_at, last_used_at \
             FROM gesang_android_biometric_keys WHERE key_id = $1",
        )
        .bind(key_id)
        .fetch_optional()
        .await?;
        row.map(|r| read_android_key(&r)).transpose()
    }

    /// Marks an Android biometric key as used.
    pub async fn touch_android_key(&self, key_id: &str) -> Result<()> {
        let now = timestamp_micros(Timestamp::now());
        query(
            self.database.executor(),
            "UPDATE gesang_android_biometric_keys SET last_used_at = $1 WHERE key_id = $2",
        )
        .bind(now)
        .bind(key_id)
        .execute()
        .await?;
        Ok(())
    }

    /// Deletes an Android biometric key belonging to `owner_id`.
    pub async fn delete_android_key(&self, owner_id: Uuid, key_id: &str) -> Result<bool> {
        let affected = query(
            self.database.executor(),
            "DELETE FROM gesang_android_biometric_keys WHERE owner_id = $1 AND key_id = $2",
        )
        .bind(owner_id)
        .bind(key_id)
        .execute()
        .await?;
        Ok(affected > 0)
    }

    /// Returns `(passkey_count, android_key_count)` for `owner_id`.
    pub async fn biometric_credential_counts(&self, owner_id: Uuid) -> Result<(usize, usize)> {
        let pk: i64 = query(
            self.database.executor(),
            "SELECT COUNT(*) AS cnt FROM gesang_webauthn_credentials WHERE owner_id = $1",
        )
        .bind(owner_id)
        .fetch_one()
        .await?
        .try_get("cnt")?;
        let ak: i64 = query(
            self.database.executor(),
            "SELECT COUNT(*) AS cnt FROM gesang_android_biometric_keys WHERE owner_id = $1",
        )
        .bind(owner_id)
        .fetch_one()
        .await?
        .try_get("cnt")?;
        Ok((pk.max(0) as usize, ak.max(0) as usize))
    }

    /// Persists a one-time authentication or step-up challenge.
    pub async fn create_auth_challenge(
        &self,
        owner_id: Option<Uuid>,
        purpose: &str,
        action_scope: Option<&str>,
        state_json: &str,
        ttl: SignedDuration,
    ) -> Result<String> {
        let challenge_id = Uuid::new_v4().to_string();
        let expires_at = Timestamp::now()
            .checked_add(ttl)
            .map_err(|_| Error::InvalidMetadata)?;
        query(
            self.database.executor(),
            "INSERT INTO gesang_auth_challenges \
             (challenge_id, owner_id, purpose, action_scope, state_json, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&challenge_id)
        .bind(owner_id)
        .bind(purpose)
        .bind(action_scope)
        .bind(state_json)
        .bind(timestamp_micros(expires_at))
        .execute()
        .await?;
        Ok(challenge_id)
    }

    /// Atomically consumes a one-time challenge if unconsumed and unexpired.
    pub async fn consume_auth_challenge(
        &self,
        challenge_id: &str,
        expected_purpose: &str,
    ) -> Result<Option<StoredAuthChallenge>> {
        let now = timestamp_micros(Timestamp::now());
        let mut tx = self.database.begin().await?;
        let row = query(
            tx.executor(),
            "SELECT challenge_id, owner_id, purpose, action_scope, state_json, expires_at, consumed_at \
             FROM gesang_auth_challenges WHERE challenge_id = $1",
        )
        .bind(challenge_id)
        .fetch_optional()
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let purpose: String = row.try_get("purpose")?;
        let expires_at: i64 = row.try_get("expires_at")?;
        let consumed_at: Option<i64> = row.try_get("consumed_at")?;
        if purpose != expected_purpose || consumed_at.is_some() || expires_at <= now {
            return Ok(None);
        }
        let affected = query(
            tx.executor(),
            "UPDATE gesang_auth_challenges SET consumed_at = $1 \
             WHERE challenge_id = $2 AND consumed_at IS NULL",
        )
        .bind(now)
        .bind(challenge_id)
        .execute()
        .await?;
        if affected != 1 {
            return Ok(None);
        }
        let challenge = StoredAuthChallenge {
            challenge_id: row.try_get("challenge_id")?,
            owner_id: row.try_get("owner_id")?,
            purpose,
            action_scope: row.try_get("action_scope")?,
            state_json: row.try_get("state_json")?,
            expires_at: row.timestamp("expires_at")?,
        };
        tx.commit().await?;
        Ok(Some(challenge))
    }

    /// Issues a single-use step-up verification receipt strictly bound to `action_scope`.
    pub async fn issue_step_up_receipt(
        &self,
        owner_id: Uuid,
        action_scope: &str,
        ttl: SignedDuration,
    ) -> Result<(String, Timestamp)> {
        let receipt_id = Uuid::new_v4().to_string();
        let expires_at = Timestamp::now()
            .checked_add(ttl)
            .map_err(|_| Error::InvalidMetadata)?;
        query(
            self.database.executor(),
            "INSERT INTO gesang_step_up_receipts (receipt_id, owner_id, action_scope, expires_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(&receipt_id)
        .bind(owner_id)
        .bind(action_scope)
        .bind(timestamp_micros(expires_at))
        .execute()
        .await?;
        Ok((receipt_id, expires_at))
    }

    /// Atomically consumes a step-up receipt only if `owner_id` and `action_scope` match.
    pub async fn consume_step_up_receipt(
        &self,
        owner_id: Uuid,
        receipt_id: &str,
        expected_action_scope: &str,
    ) -> Result<bool> {
        let now = timestamp_micros(Timestamp::now());
        let mut tx = self.database.begin().await?;
        let affected = query(
            tx.executor(),
            "UPDATE gesang_step_up_receipts SET consumed_at = $1 \
             WHERE receipt_id = $2 AND owner_id = $3 AND action_scope = $4 \
               AND consumed_at IS NULL AND expires_at > $1",
        )
        .bind(now)
        .bind(receipt_id)
        .bind(owner_id)
        .bind(expected_action_scope)
        .execute()
        .await?;
        tx.commit().await?;
        Ok(affected == 1)
    }
}

fn read_webauthn_cred(row: &Row) -> Result<StoredWebauthnCredential> {
    Ok(StoredWebauthnCredential {
        credential_id: row.try_get("credential_id")?,
        owner_id: row.try_get("owner_id")?,
        name: row.try_get("name")?,
        passkey_json: row.try_get("passkey_json")?,
        aaguid: row.try_get("aaguid")?,
        transports_json: row.try_get("transports_json")?,
        created_at: row.timestamp("created_at")?,
        last_used_at: row.optional_timestamp("last_used_at")?,
    })
}

fn read_android_key(row: &Row) -> Result<StoredAndroidKey> {
    Ok(StoredAndroidKey {
        key_id: row.try_get("key_id")?,
        owner_id: row.try_get("owner_id")?,
        device_name: row.try_get("device_name")?,
        public_key_spki_b64: row.try_get("public_key_spki_b64")?,
        created_at: row.timestamp("created_at")?,
        last_used_at: row.optional_timestamp("last_used_at")?,
    })
}
