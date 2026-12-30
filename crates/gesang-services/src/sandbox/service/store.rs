use std::num::NonZeroU32;

use gesang_core::ResourceBinding;
use gesang_plugins::ServiceEndpoint;
use sqlx::{Sqlite, SqlitePool, Transaction, types::Json};
use uuid::Uuid;

use crate::{Error, Result, access::StoredCaller};

use super::{
    super::OperationStatus,
    state::{Action, Instance, InstanceRow, OperationRow},
};

pub(super) async fn insert(
    transaction: &mut Transaction<'_, Sqlite>,
    binding: &ResourceBinding,
    profile: &str,
    creator: &StoredCaller,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO gesang_sandbox_instances (id, endpoint, profile, creator, launch) \
         VALUES ($1, $2, $3, $4, 'queued') \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(binding.id)
    .bind(Json(&binding.endpoint))
    .bind(profile)
    .bind(Json(creator))
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

pub(super) async fn read(pool: &SqlitePool, id: Uuid) -> Result<Instance> {
    sqlx::query_as::<_, InstanceRow>(
        "SELECT id, endpoint, profile, creator, launch, physical_id, \
                stop_requested, removal, stopper \
         FROM gesang_sandbox_instances \
         WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)?
    .try_into()
}

pub(super) async fn lock(transaction: &mut Transaction<'_, Sqlite>, id: Uuid) -> Result<Instance> {
    sqlx::query_as::<_, InstanceRow>(
        "SELECT id, endpoint, profile, creator, launch, physical_id, \
                stop_requested, removal, stopper \
         FROM gesang_sandbox_instances \
         WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(Error::NotFound)?
    .try_into()
}

pub(super) async fn save(
    transaction: &mut Transaction<'_, Sqlite>,
    instance: &Instance,
) -> Result<()> {
    sqlx::query(
        "UPDATE gesang_sandbox_instances \
         SET launch = $2, \
             physical_id = $3, \
             stop_requested = $4, \
             removal = $5, \
             stopper = $6, \
             updated_at = (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000) \
         WHERE id = $1",
    )
    .bind(instance.id)
    .bind(instance.launch.name())
    .bind(instance.physical_id.as_ref().map(|id| id.as_str()))
    .bind(instance.stop_requested)
    .bind(instance.removal.name())
    .bind(instance.stopper.as_ref().map(Json))
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

pub(super) async fn admit(
    transaction: &mut Transaction<'_, Sqlite>,
    resource_id: Uuid,
    request_id: Uuid,
    action: Action,
    caller: &StoredCaller,
) -> Result<OperationRow> {
    let row = sqlx::query_as::<_, OperationRow>(
        "INSERT INTO gesang_sandbox_operations (\
             resource_id, request_id, action, status, caller\
         ) \
         VALUES ($1, $2, $3, 'accepted', $4) \
         ON CONFLICT (resource_id, request_id) \
         DO UPDATE SET resource_id = gesang_sandbox_operations.resource_id \
         RETURNING resource_id, request_id, action, status, problem, caller",
    )
    .bind(resource_id)
    .bind(request_id)
    .bind(action.name())
    .bind(Json(caller))
    .fetch_one(&mut **transaction)
    .await?;
    if row.action != action.name() {
        return Err(Error::Conflict);
    }
    Ok(row)
}

pub(super) async fn operation(
    pool: &SqlitePool,
    resource_id: Uuid,
    request_id: Uuid,
) -> Result<OperationRow> {
    sqlx::query_as::<_, OperationRow>(
        "SELECT resource_id, request_id, action, status, problem, caller \
         FROM gesang_sandbox_operations \
         WHERE resource_id = $1 AND request_id = $2",
    )
    .bind(resource_id)
    .bind(request_id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

pub(super) async fn next_stop(
    pool: &SqlitePool,
    resource_id: Uuid,
    after: Option<Uuid>,
) -> Result<Option<OperationRow>> {
    Ok(sqlx::query_as::<_, OperationRow>(
        "SELECT resource_id, request_id, action, status, problem, caller \
         FROM gesang_sandbox_operations \
         WHERE resource_id = $1 AND action = 'stop' AND status IN ('accepted', 'unknown') \
           AND ($2 IS NULL OR request_id > $2) \
         ORDER BY request_id \
         LIMIT 1",
    )
    .bind(resource_id)
    .bind(after)
    .fetch_optional(pool)
    .await?)
}

pub(super) async fn finish(
    transaction: &mut Transaction<'_, Sqlite>,
    resource_id: Uuid,
    action: Action,
    status: OperationStatus,
    problem: Option<&str>,
    request_id: Option<Uuid>,
) -> Result<()> {
    sqlx::query(
        "UPDATE gesang_sandbox_operations \
         SET status = $3, \
             problem = $4, \
             updated_at = (CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000) \
         WHERE resource_id = $1 AND action = $2 \
           AND status IN ('accepted', 'unknown') \
           AND ($5 IS NULL OR request_id = $5)",
    )
    .bind(resource_id)
    .bind(action.name())
    .bind(status.name())
    .bind(problem)
    .bind(request_id)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

pub(super) async fn pending(
    pool: &SqlitePool,
    endpoint: &ServiceEndpoint,
    after: Option<Uuid>,
    batch_size: NonZeroU32,
) -> Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM gesang_sandbox_instances \
         WHERE endpoint = $1 AND ($2 IS NULL OR id > $2) \
           AND removal <> 'stopped' \
           AND (stop_requested = 1 OR launch IN ('queued', 'issued', 'allocated', 'starting')) \
         ORDER BY id \
         LIMIT $3",
    )
    .bind(Json(endpoint))
    .bind(after)
    .bind(i64::from(batch_size.get()))
    .fetch_all(pool)
    .await?)
}
