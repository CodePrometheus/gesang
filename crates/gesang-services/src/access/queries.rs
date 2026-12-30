use std::collections::BTreeSet;

use gesang_api::CapabilityScope;
use gesang_plugins::{BindingScope, PrincipalId};
use sqlx::{Sqlite, SqlitePool, Transaction, types::Json};
use uuid::Uuid;

use super::{AuthorizationRef, CredentialGrant};

#[derive(sqlx::FromRow)]
pub(super) struct CredentialRow {
    pub id: Uuid,
    pub binding: Json<BindingScope>,
    pub principal: Json<PrincipalId>,
    pub scopes: Json<BTreeSet<CapabilityScope>>,
    pub revision: i64,
}

fn timestamp_micros(time: jiff::Timestamp) -> i64 {
    // SQLite stores Unix microseconds, flooring negative fractional values.
    time.as_nanosecond().div_euclid(1_000) as i64
}

pub(super) async fn insert(
    transaction: &mut Transaction<'_, Sqlite>,
    id: Uuid,
    fingerprint: &[u8],
    grant: &CredentialGrant,
) -> sqlx::Result<bool> {
    let result = sqlx::query(
        "INSERT INTO gesang_service_credentials (\
             id, token_hash, binding, principal, scopes, expires_at\
         ) \
         SELECT $1, $2, $3, $4, $5, $6 \
         WHERE $6 > (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000)",
    )
    .bind(id)
    .bind(fingerprint)
    .bind(Json(grant.binding))
    .bind(Json(grant.principal))
    .bind(Json(&grant.scopes))
    .bind(timestamp_micros(grant.expires_at))
    .execute(&mut **transaction)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub(super) async fn authenticate(
    pool: &SqlitePool,
    fingerprint: &[u8],
) -> sqlx::Result<Option<CredentialRow>> {
    sqlx::query_as::<_, CredentialRow>(
        "SELECT id, binding, principal, scopes, revision \
         FROM gesang_service_credentials \
         WHERE token_hash = $1 \
           AND revoked_at IS NULL \
           AND expires_at > (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000)",
    )
    .bind(fingerprint)
    .fetch_optional(pool)
    .await
}

pub(super) async fn lock_grant(
    transaction: &mut Transaction<'_, Sqlite>,
    reference: &AuthorizationRef,
) -> sqlx::Result<Option<CredentialRow>> {
    sqlx::query_as::<_, CredentialRow>(
        "SELECT id, binding, principal, scopes, revision \
         FROM gesang_service_credentials \
         WHERE id = $1 \
           AND revision = $2 \
           AND revoked_at IS NULL \
           AND expires_at > (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000)",
    )
    .bind(reference.id)
    .bind(reference.revision)
    .fetch_optional(&mut **transaction)
    .await
}

pub(super) async fn replace(
    transaction: &mut Transaction<'_, Sqlite>,
    reference: &AuthorizationRef,
    scopes: &BTreeSet<CapabilityScope>,
) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar(
        "UPDATE gesang_service_credentials \
         SET scopes = $1, revision = revision + 1 \
         WHERE id = $2 \
           AND revision = $3 \
           AND revoked_at IS NULL \
           AND expires_at > (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000) \
         RETURNING revision",
    )
    .bind(Json(scopes))
    .bind(reference.id)
    .bind(reference.revision)
    .fetch_optional(&mut **transaction)
    .await
}

pub(super) async fn revoke(
    transaction: &mut Transaction<'_, Sqlite>,
    id: Uuid,
) -> sqlx::Result<bool> {
    let existing: Option<Uuid> = sqlx::query_scalar(
        "UPDATE gesang_service_credentials \
         SET revoked_at = COALESCE(\
             revoked_at, \
             (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000)\
         ) \
         WHERE id = $1 \
         RETURNING id",
    )
    .bind(id)
    .fetch_optional(&mut **transaction)
    .await?;
    Ok(existing.is_some())
}
