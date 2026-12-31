//! SQLite persistence for one-time invites, OAuth2 PKCE codes, device tokens, and push targets.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gesang_api::{
    DevicePushRegistration, DeviceSummary, PushProvider, PushRegistration, PushRegistrationStatus,
    PushTarget,
};
use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    Error, Owner, Result, Store,
    store::database::{Row, query},
};

/// Default lifetime for an issued one-time invite/login code.
pub const DEFAULT_INVITE_TTL: SignedDuration = SignedDuration::from_secs(15 * 60);
/// Default lifetime for an OAuth2 PKCE authorization code.
pub const DEFAULT_AUTH_CODE_TTL: SignedDuration = SignedDuration::from_secs(5 * 60);
/// Default lifetime for a device access token.
pub const DEFAULT_ACCESS_TOKEN_TTL: SignedDuration = SignedDuration::from_secs(60 * 60);
/// Default lifetime for a rotating device refresh token.
pub const DEFAULT_REFRESH_TOKEN_TTL: SignedDuration = SignedDuration::from_secs(30 * 24 * 60 * 60);

/// Newly issued one-time invite/login code (plaintext returned once at issuance).
#[derive(Clone)]
pub struct IssuedInvite {
    /// Stable invite record identifier.
    pub id: Uuid,
    /// Bound owner identity.
    pub owner_id: Uuid,
    /// Single-use plaintext code; only its SHA-256 hash is stored.
    pub code: Zeroizing<String>,
    /// Scopes granted when exchanged.
    pub scopes: Vec<String>,
    /// Expiration timestamp.
    pub expires_at: Timestamp,
}

impl std::fmt::Debug for IssuedInvite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedInvite")
            .field("id", &self.id)
            .field("owner_id", &self.owner_id)
            .field("scopes", &self.scopes)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Verified device access session returned by bearer authentication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSession {
    /// Authenticated device identifier.
    pub device_id: Uuid,
    /// Bound owner identity.
    pub owner: Owner,
    /// Granted scopes.
    pub scopes: Vec<String>,
}

/// Fresh token pair returned by authorization-code exchange or refresh rotation.
#[derive(Clone)]
pub struct IssuedDeviceTokens {
    /// Stable device identifier.
    pub device_id: Uuid,
    /// Bound owner identifier.
    pub owner_id: Uuid,
    /// Newly minted bearer access token.
    pub access_token: Zeroizing<String>,
    /// Access token lifetime in seconds.
    pub expires_in_secs: u64,
    /// Newly minted rotating refresh token.
    pub refresh_token: Zeroizing<String>,
    /// Granted scopes (never escalated on refresh).
    pub scopes: Vec<String>,
}

impl std::fmt::Debug for IssuedDeviceTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedDeviceTokens")
            .field("device_id", &self.device_id)
            .field("owner_id", &self.owner_id)
            .field("expires_in_secs", &self.expires_in_secs)
            .field("scopes", &self.scopes)
            .finish_non_exhaustive()
    }
}

/// Stored active push destination for delivery by a `PushSender`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredPushTarget {
    /// Target device identifier.
    pub device_id: Uuid,
    /// Owning user identifier.
    pub owner_id: Uuid,
    /// Delivery provider.
    pub provider: PushProvider,
    /// Provider project identifier.
    pub project_id: String,
    /// Typed destination endpoint or installation ID.
    pub target: PushTarget,
}

/// Parameters for issuing an OAuth2 PKCE authorization code after redeeming an invite.
#[derive(Clone, Debug)]
pub struct AuthorizePkceRequest {
    /// Plaintext one-time invite/login code.
    pub invite_code: String,
    /// OAuth2 client identifier.
    pub client_id: String,
    /// Registered callback URI.
    pub redirect_uri: String,
    /// Base64url SHA-256 PKCE code challenge.
    pub code_challenge: String,
    /// Must strictly be `"S256"`.
    pub code_challenge_method: String,
    /// Requested scopes (must be a subset of the invite's scopes; empty inherits invite scopes).
    pub requested_scopes: Vec<String>,
    /// Human-readable device name.
    pub device_name: String,
    /// Code lifetime.
    pub ttl: SignedDuration,
}

/// Parameters for exchanging an OAuth2 authorization code for device tokens.
#[derive(Clone, Debug)]
pub struct ExchangeAuthCodeRequest {
    /// Plaintext authorization code.
    pub code: String,
    /// Client identifier matching the authorize call.
    pub client_id: String,
    /// Redirect URI matching the authorize call.
    pub redirect_uri: String,
    /// PKCE code verifier whose SHA-256 digest must match `code_challenge`.
    pub code_verifier: String,
    /// Access token TTL.
    pub access_ttl: SignedDuration,
    /// Refresh token TTL.
    pub refresh_ttl: SignedDuration,
}

impl Store {
    /// Issues a single-use, time-bounded invite/login code stored only as a SHA-256 digest.
    pub async fn issue_invite(
        &self,
        owner: &Owner,
        scopes: Vec<String>,
        ttl: SignedDuration,
    ) -> Result<IssuedInvite> {
        let now = Timestamp::now();
        let expires_at = now
            .checked_add(ttl)
            .map_err(|_| Error::InvalidCommand("invalid invite ttl".into()))?;
        if ttl.as_millis() <= 0 {
            return Err(Error::InvalidCommand("invite ttl must be positive".into()));
        }
        let code = generate_secret("gsi_")?;
        let code_hash = sha256_bytes(code.as_bytes());
        let id = Uuid::new_v4();
        let scopes_json = serde_json::to_string(&scopes)?;
        query(
            self.database.executor(),
            "INSERT INTO gesang_invites(id, owner_id, code_hash, scopes, expires_at) \
             VALUES($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(owner.id)
        .bind(code_hash.as_slice())
        .bind(scopes_json)
        .bind_timestamp(expires_at)
        .execute()
        .await?;
        Ok(IssuedInvite {
            id,
            owner_id: owner.id,
            code,
            scopes,
            expires_at,
        })
    }

    /// Consumes a one-time invite code and issues a PKCE `S256` authorization code atomically.
    pub async fn authorize_with_invite(
        &self,
        req: &AuthorizePkceRequest,
    ) -> Result<(Zeroizing<String>, Uuid)> {
        if req.code_challenge_method != "S256" {
            return Err(Error::InvalidCommand(
                "only PKCE S256 code_challenge_method is permitted".into(),
            ));
        }
        if req.code_challenge.trim().is_empty()
            || req.client_id.trim().is_empty()
            || req.redirect_uri.trim().is_empty()
            || req.ttl.as_millis() <= 0
        {
            return Err(Error::InvalidCommand("invalid authorize request".into()));
        }
        let invite_hash = sha256_bytes(req.invite_code.as_bytes());
        let now = Timestamp::now();
        let now_micros = now.as_nanosecond().div_euclid(1_000) as i64;
        let expires_at = now
            .checked_add(req.ttl)
            .map_err(|_| Error::InvalidCommand("invalid auth code ttl".into()))?;
        let auth_code = generate_secret("gsc_")?;
        let auth_hash = sha256_bytes(auth_code.as_bytes());
        let code_id = Uuid::new_v4();
        let device_name = if req.device_name.trim().is_empty() {
            "client-device".to_owned()
        } else {
            req.device_name.trim().to_owned()
        };

        let mut tx = self.database.begin().await?;
        let invite = query(
            tx.executor(),
            "UPDATE gesang_invites SET consumed_at = $1 \
             WHERE code_hash = $2 AND consumed_at IS NULL AND expires_at > $1 \
             RETURNING owner_id, scopes",
        )
        .bind(now_micros)
        .bind(invite_hash.as_slice())
        .fetch_optional()
        .await?
        .ok_or(Error::Forbidden)?;

        let owner_id: Uuid = invite.try_get("owner_id")?;
        let invite_scopes_raw: String = invite.try_get("scopes")?;
        let invite_scopes: Vec<String> = serde_json::from_str(&invite_scopes_raw)?;
        let granted_scopes = resolve_subset_scopes(&invite_scopes, &req.requested_scopes)?;
        let granted_json = serde_json::to_string(&granted_scopes)?;

        query(
            tx.executor(),
            "INSERT INTO gesang_oauth_codes(\
                id, owner_id, code_hash, client_id, redirect_uri, code_challenge, \
                code_challenge_method, scopes, device_name, expires_at\
             ) VALUES($1, $2, $3, $4, $5, $6, 'S256', $7, $8, $9)",
        )
        .bind(code_id)
        .bind(owner_id)
        .bind(auth_hash.as_slice())
        .bind(&req.client_id)
        .bind(&req.redirect_uri)
        .bind(&req.code_challenge)
        .bind(granted_json)
        .bind(device_name)
        .bind_timestamp(expires_at)
        .execute()
        .await?;

        tx.commit().await?;
        Ok((auth_code, owner_id))
    }

    /// Exchanges a single-use PKCE `S256` authorization code for persisted device tokens.
    pub async fn exchange_auth_code(
        &self,
        req: &ExchangeAuthCodeRequest,
    ) -> Result<IssuedDeviceTokens> {
        if !is_valid_pkce_verifier(&req.code_verifier) {
            return Err(Error::InvalidCommand("invalid PKCE code_verifier".into()));
        }
        if req.access_ttl.as_millis() <= 0 || req.refresh_ttl.as_millis() <= 0 {
            return Err(Error::InvalidCommand("token ttl must be positive".into()));
        }
        let code_hash = sha256_bytes(req.code.as_bytes());
        let now = Timestamp::now();
        let now_micros = now.as_nanosecond().div_euclid(1_000) as i64;

        let mut tx = self.database.begin().await?;
        let row = query(
            tx.executor(),
            "UPDATE gesang_oauth_codes SET consumed_at = $1 \
             WHERE code_hash = $2 AND consumed_at IS NULL AND expires_at > $1 \
             RETURNING owner_id, client_id, redirect_uri, code_challenge, code_challenge_method, scopes, device_name",
        )
        .bind(now_micros)
        .bind(code_hash.as_slice())
        .fetch_optional()
        .await?
        .ok_or(Error::Forbidden)?;

        let stored_client: String = row.try_get("client_id")?;
        let stored_redirect: String = row.try_get("redirect_uri")?;
        let stored_challenge: String = row.try_get("code_challenge")?;
        let stored_method: String = row.try_get("code_challenge_method")?;
        if stored_method != "S256"
            || stored_client != req.client_id
            || stored_redirect != req.redirect_uri
        {
            return Err(Error::Forbidden);
        }
        let computed_challenge = compute_pkce_s256(&req.code_verifier);
        if !constant_time_eq(computed_challenge.as_bytes(), stored_challenge.as_bytes()) {
            return Err(Error::Forbidden);
        }

        let owner_id: Uuid = row.try_get("owner_id")?;
        let scopes_raw: String = row.try_get("scopes")?;
        let scopes: Vec<String> = serde_json::from_str(&scopes_raw)?;
        let device_name: String = row.try_get("device_name")?;
        let device_id = Uuid::new_v4();
        let access_token = generate_secret("gsa_")?;
        let refresh_token = generate_secret("gsr_")?;
        let access_hash = sha256_bytes(access_token.as_bytes());
        let refresh_hash = sha256_bytes(refresh_token.as_bytes());
        let access_expires_at = now
            .checked_add(req.access_ttl)
            .map_err(|_| Error::InvalidCommand("invalid access token ttl".into()))?;
        let refresh_expires_at = now
            .checked_add(req.refresh_ttl)
            .map_err(|_| Error::InvalidCommand("invalid refresh token ttl".into()))?;

        query(
            tx.executor(),
            "INSERT INTO gesang_devices(\
                id, owner_id, name, scopes, access_token_hash, refresh_token_hash, \
                access_expires_at, refresh_expires_at, last_used_at\
             ) VALUES($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(device_id)
        .bind(owner_id)
        .bind(device_name)
        .bind(scopes_raw)
        .bind(access_hash.as_slice())
        .bind(refresh_hash.as_slice())
        .bind_timestamp(access_expires_at)
        .bind_timestamp(refresh_expires_at)
        .bind_timestamp(now)
        .execute()
        .await?;

        tx.commit().await?;
        Ok(IssuedDeviceTokens {
            device_id,
            owner_id,
            access_token,
            expires_in_secs: (req.access_ttl.as_secs().max(1)) as u64,
            refresh_token,
            scopes,
        })
    }

    /// Rotates a device's refresh token without allowing scope escalation.
    pub async fn rotate_device_refresh_token(
        &self,
        refresh_token: &str,
        requested_scopes: &[String],
        access_ttl: SignedDuration,
        refresh_ttl: SignedDuration,
    ) -> Result<IssuedDeviceTokens> {
        if access_ttl.as_millis() <= 0 || refresh_ttl.as_millis() <= 0 {
            return Err(Error::InvalidCommand("token ttl must be positive".into()));
        }
        let refresh_hash = sha256_bytes(refresh_token.as_bytes());
        let now = Timestamp::now();
        let now_micros = now.as_nanosecond().div_euclid(1_000) as i64;
        let new_access = generate_secret("gsa_")?;
        let new_refresh = generate_secret("gsr_")?;
        let new_access_hash = sha256_bytes(new_access.as_bytes());
        let new_refresh_hash = sha256_bytes(new_refresh.as_bytes());
        let access_expires_at = now
            .checked_add(access_ttl)
            .map_err(|_| Error::InvalidCommand("invalid access token ttl".into()))?;
        let refresh_expires_at = now
            .checked_add(refresh_ttl)
            .map_err(|_| Error::InvalidCommand("invalid refresh token ttl".into()))?;

        let mut tx = self.database.begin().await?;
        let existing = query(
            tx.executor(),
            "SELECT id, owner_id, scopes FROM gesang_devices \
             WHERE refresh_token_hash = $1 AND revoked_at IS NULL AND refresh_expires_at > $2",
        )
        .bind(refresh_hash.as_slice())
        .bind(now_micros)
        .fetch_optional()
        .await?;

        let Some(existing) = existing else {
            // Replay detection: if a previously rotated refresh token is presented again,
            // revoke the entire device session immediately.
            let replayed = query(
                tx.executor(),
                "UPDATE gesang_devices SET revoked_at = $1 \
                 WHERE previous_refresh_token_hash = $2 AND revoked_at IS NULL \
                 RETURNING id",
            )
            .bind(now_micros)
            .bind(refresh_hash.as_slice())
            .fetch_optional()
            .await?;
            if let Some(row) = replayed {
                let device_id: Uuid = row.try_get("id")?;
                tx.commit().await?;
                return Err(Error::RefreshTokenReplayed(device_id));
            }
            return Err(Error::Forbidden);
        };

        let device_id: Uuid = existing.try_get("id")?;
        let owner_id: Uuid = existing.try_get("owner_id")?;
        let scopes_raw: String = existing.try_get("scopes")?;
        let granted_scopes: Vec<String> = serde_json::from_str(&scopes_raw)?;
        let effective_scopes = resolve_subset_scopes(&granted_scopes, requested_scopes)?;
        let effective_json = serde_json::to_string(&effective_scopes)?;

        let updated = query(
            tx.executor(),
            "UPDATE gesang_devices \
             SET access_token_hash = $1, \
                 previous_refresh_token_hash = refresh_token_hash, \
                 refresh_token_hash = $2, \
                 access_expires_at = $3, refresh_expires_at = $4, \
                 scopes = $5, last_used_at = $6 \
             WHERE id = $7 AND refresh_token_hash = $8 AND revoked_at IS NULL",
        )
        .bind(new_access_hash.as_slice())
        .bind(new_refresh_hash.as_slice())
        .bind_timestamp(access_expires_at)
        .bind_timestamp(refresh_expires_at)
        .bind(effective_json)
        .bind_timestamp(now)
        .bind(device_id)
        .bind(refresh_hash.as_slice())
        .execute()
        .await?;
        if updated != 1 {
            return Err(Error::Forbidden);
        }

        tx.commit().await?;
        Ok(IssuedDeviceTokens {
            device_id,
            owner_id,
            access_token: new_access,
            expires_in_secs: (access_ttl.as_secs().max(1)) as u64,
            refresh_token: new_refresh,
            scopes: effective_scopes,
        })
    }

    /// Verifies a device bearer access token, immediately rejecting revoked or expired tokens.
    ///
    /// Performs a read-only `SELECT` first and only updates `last_used_at` when missing or older
    /// than 60 seconds to avoid SQLite write-lock amplification on every request.
    pub async fn authenticate_device_token(&self, token: &str) -> Result<Option<DeviceSession>> {
        let token_hash = sha256_bytes(token.as_bytes());
        let now = Timestamp::now();
        let now_micros = now.as_nanosecond().div_euclid(1_000) as i64;
        let row = query(
            self.database.executor(),
            "SELECT id, owner_id, scopes, last_used_at FROM gesang_devices \
             WHERE access_token_hash = $1 AND revoked_at IS NULL AND access_expires_at > $2",
        )
        .bind(token_hash.as_slice())
        .bind(now_micros)
        .fetch_optional()
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let device_id: Uuid = row.try_get("id")?;
        let owner_id: Uuid = row.try_get("owner_id")?;
        let scopes_raw: String = row.try_get("scopes")?;
        let last_used_at: Option<i64> = row.try_get("last_used_at")?;
        let scopes: Vec<String> = serde_json::from_str(&scopes_raw)?;
        let should_touch =
            last_used_at.is_none_or(|prev| now_micros.saturating_sub(prev) >= 60_000_000);
        if should_touch {
            let _ = query(
                self.database.executor(),
                "UPDATE gesang_devices SET last_used_at = $1 \
                 WHERE id = $2 AND revoked_at IS NULL",
            )
            .bind(now_micros)
            .bind(device_id)
            .execute()
            .await;
        }
        Ok(Some(DeviceSession {
            device_id,
            owner: Owner { id: owner_id },
            scopes,
        }))
    }

    /// Lists devices registered for an owner (or all devices when `owner` is `None`).
    pub async fn list_devices(&self, owner: Option<&Owner>) -> Result<Vec<DeviceSummary>> {
        let rows = match owner {
            Some(owner) => {
                query(
                    self.database.executor(),
                    "SELECT id, owner_id, name, scopes, created_at, last_used_at, revoked_at \
                     FROM gesang_devices WHERE owner_id = $1 ORDER BY created_at DESC",
                )
                .bind(owner.id)
                .fetch_all()
                .await?
            }
            None => {
                query(
                    self.database.executor(),
                    "SELECT id, owner_id, name, scopes, created_at, last_used_at, revoked_at \
                     FROM gesang_devices ORDER BY created_at DESC",
                )
                .fetch_all()
                .await?
            }
        };
        rows.iter().map(read_device_summary).collect()
    }

    /// Immediately revokes a single device and its push registration.
    pub async fn revoke_device(&self, owner: Option<&Owner>, device_id: Uuid) -> Result<()> {
        let now = Timestamp::now().as_nanosecond().div_euclid(1_000) as i64;
        let mut tx = self.database.begin().await?;
        let rows =
            match owner {
                Some(owner) => {
                    query(
                        tx.executor(),
                        "UPDATE gesang_devices SET revoked_at = COALESCE(revoked_at, $1) \
                     WHERE id = $2 AND owner_id = $3",
                    )
                    .bind(now)
                    .bind(device_id)
                    .bind(owner.id)
                    .execute()
                    .await?
                }
                None => query(
                    tx.executor(),
                    "UPDATE gesang_devices SET revoked_at = COALESCE(revoked_at, $1) WHERE id = $2",
                )
                .bind(now)
                .bind(device_id)
                .execute()
                .await?,
            };
        if rows == 0 {
            return Err(Error::NotFound);
        }
        query(
            tx.executor(),
            "UPDATE gesang_device_push_targets SET status = 'revoked', updated_at = $1 \
             WHERE device_id = $2",
        )
        .bind(now)
        .bind(device_id)
        .execute()
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Registers or replaces a push destination for an active device owned by `owner`.
    pub async fn register_device_push(
        &self,
        owner: &Owner,
        device_id: Uuid,
        registration: &PushRegistration,
    ) -> Result<DevicePushRegistration> {
        let provider_str = match registration.provider {
            PushProvider::UnifiedPush => "unified_push",
            PushProvider::Fcm => "fcm",
        };
        match (&registration.provider, &registration.target) {
            (PushProvider::UnifiedPush, PushTarget::UnifiedPush { endpoint })
                if !endpoint.trim().is_empty() => {}
            (PushProvider::Fcm, PushTarget::FirebaseInstallation { id })
                if !id.trim().is_empty() => {}
            _ => {
                return Err(Error::InvalidCommand(
                    "push target kind does not match provider".into(),
                ));
            }
        }
        let target_json = serde_json::to_string(&registration.target)?;
        let now = Timestamp::now();
        let mut tx = self.database.begin().await?;
        let active_device = query(
            tx.executor(),
            "SELECT id FROM gesang_devices WHERE id = $1 AND owner_id = $2 AND revoked_at IS NULL",
        )
        .bind(device_id)
        .bind(owner.id)
        .fetch_optional()
        .await?;
        if active_device.is_none() {
            return Err(Error::NotFound);
        }
        query(
            tx.executor(),
            "INSERT INTO gesang_device_push_targets(device_id, owner_id, provider, project_id, target_json, status, updated_at) \
             VALUES($1, $2, $3, $4, $5, 'registered', $6) \
             ON CONFLICT(device_id) DO UPDATE SET \
                owner_id = excluded.owner_id, \
                provider = excluded.provider, \
                project_id = excluded.project_id, \
                target_json = excluded.target_json, \
                status = 'registered', \
                updated_at = excluded.updated_at",
        )
        .bind(device_id)
        .bind(owner.id)
        .bind(provider_str)
        .bind(&registration.project_id)
        .bind(target_json)
        .bind_timestamp(now)
        .execute()
        .await?;
        tx.commit().await?;
        Ok(DevicePushRegistration {
            device_id,
            status: PushRegistrationStatus::Registered,
        })
    }

    /// Revokes a device's push target without revoking its login session.
    pub async fn revoke_device_push(&self, owner: &Owner, device_id: Uuid) -> Result<()> {
        let now = Timestamp::now();
        let rows = query(
            self.database.executor(),
            "UPDATE gesang_device_push_targets SET status = 'revoked', updated_at = $1 \
             WHERE device_id = $2 AND owner_id = $3",
        )
        .bind_timestamp(now)
        .bind(device_id)
        .bind(owner.id)
        .execute()
        .await?;
        if rows == 0 {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    /// Lists active push destinations belonging to `owner`'s non-revoked devices.
    pub async fn active_push_targets(&self, owner: &Owner) -> Result<Vec<RegisteredPushTarget>> {
        let rows = query(
            self.database.executor(),
            "SELECT p.device_id, p.owner_id, p.provider, p.project_id, p.target_json \
             FROM gesang_device_push_targets p \
             JOIN gesang_devices d ON d.id = p.device_id \
             WHERE p.owner_id = $1 AND p.status = 'registered' AND d.revoked_at IS NULL",
        )
        .bind(owner.id)
        .fetch_all()
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let provider_raw: String = row.try_get("provider")?;
            let provider = match provider_raw.as_str() {
                "unified_push" => PushProvider::UnifiedPush,
                "fcm" => PushProvider::Fcm,
                _ => continue,
            };
            let target_raw: String = row.try_get("target_json")?;
            let target: PushTarget = serde_json::from_str(&target_raw)?;
            out.push(RegisteredPushTarget {
                device_id: row.try_get("device_id")?,
                owner_id: row.try_get("owner_id")?,
                provider,
                project_id: row.try_get("project_id")?,
                target,
            });
        }
        Ok(out)
    }
}

fn read_device_summary(row: &Row) -> Result<DeviceSummary> {
    let scopes_raw: String = row.try_get("scopes")?;
    let scopes: Vec<String> = serde_json::from_str(&scopes_raw)?;
    Ok(DeviceSummary {
        id: row.try_get("id")?,
        owner_id: row.try_get("owner_id")?,
        name: row.try_get("name")?,
        scopes,
        created_at: row.timestamp("created_at")?,
        last_used_at: row.optional_timestamp("last_used_at")?,
        revoked_at: row.optional_timestamp("revoked_at")?,
    })
}

fn resolve_subset_scopes(allowed: &[String], requested: &[String]) -> Result<Vec<String>> {
    if requested.is_empty() {
        return Ok(allowed.to_vec());
    }
    let mut result = Vec::with_capacity(requested.len());
    for scope in requested {
        if !allowed.iter().any(|item| item == scope) {
            return Err(Error::Forbidden);
        }
        if !result.iter().any(|item| item == scope) {
            result.push(scope.clone());
        }
    }
    Ok(result)
}

/// Computes RFC 7636 PKCE `S256` challenge (`BASE64URL_NO_PAD(SHA256(verifier))`).
#[must_use]
pub fn compute_pkce_s256(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn is_valid_pkce_verifier(verifier: &str) -> bool {
    let len = verifier.len();
    (43..=128).contains(&len)
        && verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

pub(crate) fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    Sha256::digest(input).into()
}

pub(crate) fn generate_secret(prefix: &str) -> Result<Zeroizing<String>> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| Error::Uncertain("OS randomness unavailable".into()))?;
    let encoded = URL_SAFE_NO_PAD.encode(bytes);
    Ok(Zeroizing::new(format!("{prefix}{encoded}")))
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0_u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}
