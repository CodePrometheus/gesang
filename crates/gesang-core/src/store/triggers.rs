use std::collections::BTreeMap;

use gesang_api::{CommandAuthorization, CommandReceipt, CommandSubmission};
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    CommandRequirements, Error, Owner, RequiredAuthority, Result, Schedule, ScheduleDefinition,
    ScheduleSpec, Store, WebhookFilter, WebhookOutcome, WebhookTrigger, WebhookTriggerDefinition,
    schedule_fire_request_id,
    store::{
        check_scopes, command_aad,
        database::{Row, query, query_scalar, statement},
        positive_duration, read_grant, schedule,
    },
    verify_hmac_sha256,
};

/// Result of firing one due 7x24 schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleFire {
    /// Schedule that fired.
    pub schedule_id: Uuid,
    /// Target agent woken and commanded.
    pub agent_id: Uuid,
    /// Deterministic idempotent command request identifier for this fire slot.
    pub request_id: Uuid,
    /// Timestamp observed when the schedule fired.
    pub fired_at: Timestamp,
    /// Next scheduled fire timestamp.
    pub next_fire_at: Timestamp,
}

impl Store {
    /// Persists a new 7x24 schedule for an agent owned by `owner`.
    pub async fn create_schedule(
        &self,
        owner: &Owner,
        agent_id: Uuid,
        definition: &ScheduleDefinition,
        requirements: &CommandRequirements,
    ) -> Result<Schedule> {
        if definition.name.trim().is_empty() {
            return Err(Error::InvalidCommand(
                "schedule name cannot be empty".into(),
            ));
        }
        definition.spec.validate()?;

        let mut tx = self.database.begin().await?;
        query_scalar::<Uuid>(
            tx.executor(),
            statement!(
                "SELECT id FROM gesang_agents WHERE id=$1 AND owner_id=$2",
                [" FOR SHARE", ""]
            ),
        )
        .bind(agent_id)
        .bind(owner.id)
        .fetch_optional()
        .await?
        .ok_or(Error::NotFound)?;

        let authority =
            validate_trigger_authority(&mut tx, agent_id, &definition.authorization, requirements)
                .await?;

        let now = query(tx.executor(), statement!("SELECT ", clock, " AS now"))
            .fetch_one()
            .await?
            .timestamp("now")?;
        let next_fire_at = definition.spec.next_fire_after(now)?;
        let id = Uuid::new_v4();

        let inserted = query(
            tx.executor(),
            "INSERT INTO gesang_schedules(id,agent_id,owner_id,name,spec,command_authorization,payload,authority,scopes,enabled,next_fire_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(agent_id,name) DO NOTHING RETURNING *",
        )
        .bind(id)
        .bind(agent_id)
        .bind(owner.id)
        .bind(&definition.name)
        .bind(serde_json::to_value(&definition.spec)?)
        .bind(serde_json::to_value(&definition.authorization)?)
        .bind(&definition.payload)
        .bind(authority)
        .bind(serde_json::to_value(&requirements.scopes)?)
        .bind(definition.enabled)
        .bind_timestamp(next_fire_at)
        .fetch_optional()
        .await?
        .ok_or(Error::RequestConflict)?;

        let created = read_schedule(&inserted)?;
        tx.commit().await?;
        Ok(created)
    }

    /// Lists all 7x24 schedules for an agent owned by `owner`.
    pub async fn list_schedules(&self, owner: &Owner, agent_id: Uuid) -> Result<Vec<Schedule>> {
        let rows = query(
            self.database.executor(),
            "SELECT s.* FROM gesang_schedules s JOIN gesang_agents a ON a.id=s.agent_id WHERE s.agent_id=$1 AND a.owner_id=$2 ORDER BY s.created_at,s.id",
        )
        .bind(agent_id)
        .bind(owner.id)
        .fetch_all()
        .await?;
        rows.iter().map(read_schedule).collect()
    }

    /// Enables or disables an existing schedule within the authenticated owner's scope.
    pub async fn set_schedule_enabled(
        &self,
        owner: &Owner,
        agent_id: Uuid,
        schedule_id: Uuid,
        enabled: bool,
    ) -> Result<Schedule> {
        let mut tx = self.database.begin().await?;
        let row = query(
            tx.executor(),
            statement!(
                "SELECT s.*,",
                clock,
                " AS observed_now FROM gesang_schedules s JOIN gesang_agents a ON a.id=s.agent_id WHERE s.id=$1 AND s.agent_id=$2 AND a.owner_id=$3",
                [" FOR UPDATE OF s", ""]
            ),
        )
        .bind(schedule_id)
        .bind(agent_id)
        .bind(owner.id)
        .fetch_optional()
        .await?
        .ok_or(Error::NotFound)?;

        let observed_now = row.timestamp("observed_now")?;
        let current = read_schedule(&row)?;
        let next_fire_at = if enabled && current.next_fire_at <= observed_now {
            current.spec.next_fire_after(observed_now)?
        } else {
            current.next_fire_at
        };

        let updated = query(
            tx.executor(),
            statement!(
                "UPDATE gesang_schedules SET enabled=$1,next_fire_at=$2,updated_at=",
                clock,
                " WHERE id=$3 RETURNING *"
            ),
        )
        .bind(enabled)
        .bind_timestamp(next_fire_at)
        .bind(schedule_id)
        .fetch_one()
        .await?;

        let result = read_schedule(&updated)?;
        tx.commit().await?;
        Ok(result)
    }

    /// Deletes a schedule within the authenticated owner's scope.
    pub async fn delete_schedule(
        &self,
        owner: &Owner,
        agent_id: Uuid,
        schedule_id: Uuid,
    ) -> Result<()> {
        let deleted = query(
            self.database.executor(),
            "DELETE FROM gesang_schedules WHERE id=$1 AND agent_id=$2 AND owner_id=$3",
        )
        .bind(schedule_id)
        .bind(agent_id)
        .bind(owner.id)
        .execute()
        .await?;
        if deleted == 0 {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    /// Atomically fires at most one due enabled schedule, enqueuing an idempotent command and wake.
    pub async fn fire_due_schedule(&self) -> Result<Option<ScheduleFire>> {
        let mut tx = self.database.begin().await?;
        let Some(row) = query(
            tx.executor(),
            statement!(
                "SELECT *,",
                clock,
                " AS observed_now FROM gesang_schedules WHERE enabled=$1 AND next_fire_at<=",
                clock,
                " ORDER BY next_fire_at,id",
                [" FOR UPDATE SKIP LOCKED", ""],
                " LIMIT 1"
            ),
        )
        .bind(true)
        .fetch_optional()
        .await?
        else {
            tx.commit().await?;
            return Ok(None);
        };

        let observed_now = row.timestamp("observed_now")?;
        let schedule_id: Uuid = row.try_get("id")?;
        let agent_id: Uuid = row.try_get("agent_id")?;
        let spec: ScheduleSpec = serde_json::from_value(row.try_get("spec")?)?;
        let authorization: CommandAuthorization =
            serde_json::from_value(row.try_get("command_authorization")?)?;
        let payload: Value = row.try_get("payload")?;
        let authority: String = row.try_get("authority")?;
        let scopes_value: Value = row.try_get("scopes")?;
        let scheduled_for = row.timestamp("next_fire_at")?;

        let request_id = schedule_fire_request_id(schedule_id, scheduled_for);
        let next_fire_at = spec.next_fire_after(observed_now)?;

        self.enqueue_trigger_command(
            &mut tx,
            agent_id,
            request_id,
            &authorization,
            &payload,
            &authority,
            &scopes_value,
        )
        .await?;

        query(
            tx.executor(),
            "UPDATE gesang_schedules SET next_fire_at=$1,last_fired_at=$2,last_request_id=$3,fire_count=fire_count+1,updated_at=$2 WHERE id=$4",
        )
        .bind_timestamp(next_fire_at)
        .bind_timestamp(observed_now)
        .bind(request_id)
        .bind(schedule_id)
        .execute()
        .await?;

        tx.commit().await?;
        Ok(Some(ScheduleFire {
            schedule_id,
            agent_id,
            request_id,
            fired_at: observed_now,
            next_fire_at,
        }))
    }

    /// Persists a new HMAC-SHA256 webhook trigger with sealed secret and declarative pre-filter.
    pub async fn create_webhook_trigger(
        &self,
        owner: &Owner,
        agent_id: Uuid,
        definition: &WebhookTriggerDefinition,
        requirements: &CommandRequirements,
    ) -> Result<WebhookTrigger> {
        if definition.name.trim().is_empty() {
            return Err(Error::InvalidCommand(
                "webhook trigger name cannot be empty".into(),
            ));
        }
        if definition.secret.is_empty() {
            return Err(Error::InvalidCommand(
                "webhook trigger secret cannot be empty".into(),
            ));
        }
        definition.filter.validate()?;

        let mut tx = self.database.begin().await?;
        query_scalar::<Uuid>(
            tx.executor(),
            statement!(
                "SELECT id FROM gesang_agents WHERE id=$1 AND owner_id=$2",
                [" FOR SHARE", ""]
            ),
        )
        .bind(agent_id)
        .bind(owner.id)
        .fetch_optional()
        .await?
        .ok_or(Error::NotFound)?;

        let authority =
            validate_trigger_authority(&mut tx, agent_id, &definition.authorization, requirements)
                .await?;

        let id = Uuid::new_v4();
        let sealed_secret = self.key.seal(
            &webhook_secret_aad(agent_id, id),
            definition.secret.as_bytes(),
        )?;

        let inserted = query(
            tx.executor(),
            "INSERT INTO gesang_webhook_triggers(id,agent_id,owner_id,name,sealed_secret,filter,command_authorization,payload,authority,scopes,enabled) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(agent_id,name) DO NOTHING RETURNING *",
        )
        .bind(id)
        .bind(agent_id)
        .bind(owner.id)
        .bind(&definition.name)
        .bind(sealed_secret)
        .bind(serde_json::to_value(&definition.filter)?)
        .bind(serde_json::to_value(&definition.authorization)?)
        .bind(&definition.payload)
        .bind(authority)
        .bind(serde_json::to_value(&requirements.scopes)?)
        .bind(definition.enabled)
        .fetch_optional()
        .await?
        .ok_or(Error::RequestConflict)?;

        let created = read_webhook_trigger(&inserted)?;
        tx.commit().await?;
        Ok(created)
    }

    /// Lists all webhook triggers for an agent owned by `owner`.
    pub async fn list_webhook_triggers(
        &self,
        owner: &Owner,
        agent_id: Uuid,
    ) -> Result<Vec<WebhookTrigger>> {
        let rows = query(
            self.database.executor(),
            "SELECT w.* FROM gesang_webhook_triggers w JOIN gesang_agents a ON a.id=w.agent_id WHERE w.agent_id=$1 AND a.owner_id=$2 ORDER BY w.created_at,w.id",
        )
        .bind(agent_id)
        .bind(owner.id)
        .fetch_all()
        .await?;
        rows.iter().map(read_webhook_trigger).collect()
    }

    /// Enables or disables an existing webhook trigger within the authenticated owner's scope.
    pub async fn set_webhook_trigger_enabled(
        &self,
        owner: &Owner,
        agent_id: Uuid,
        trigger_id: Uuid,
        enabled: bool,
    ) -> Result<WebhookTrigger> {
        let updated = query(
            self.database.executor(),
            statement!(
                "UPDATE gesang_webhook_triggers SET enabled=$1,updated_at=",
                clock,
                " WHERE id=$2 AND agent_id=$3 AND owner_id=$4 RETURNING *"
            ),
        )
        .bind(enabled)
        .bind(trigger_id)
        .bind(agent_id)
        .bind(owner.id)
        .fetch_optional()
        .await?
        .ok_or(Error::NotFound)?;
        read_webhook_trigger(&updated)
    }

    /// Deletes a webhook trigger within the authenticated owner's scope.
    pub async fn delete_webhook_trigger(
        &self,
        owner: &Owner,
        agent_id: Uuid,
        trigger_id: Uuid,
    ) -> Result<()> {
        let deleted = query(
            self.database.executor(),
            "DELETE FROM gesang_webhook_triggers WHERE id=$1 AND agent_id=$2 AND owner_id=$3",
        )
        .bind(trigger_id)
        .bind(agent_id)
        .bind(owner.id)
        .execute()
        .await?;
        if deleted == 0 {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    /// Verifies an incoming webhook HMAC-SHA256 signature and pre-filter in the control plane.
    ///
    /// Noise deliveries are rejected before creating any command or wake record. Matching
    /// deliveries are deduplicated by `delivery_id` and atomically enqueued with a wake.
    pub async fn ingest_webhook(
        &self,
        trigger_id: Uuid,
        delivery_id: &str,
        signature_header: &str,
        headers: &BTreeMap<String, String>,
        body: &[u8],
    ) -> Result<WebhookOutcome> {
        if delivery_id.trim().is_empty() {
            return Err(Error::InvalidCommand(
                "webhook delivery_id cannot be empty".into(),
            ));
        }

        let row = query(
            self.database.executor(),
            "SELECT * FROM gesang_webhook_triggers WHERE id=$1",
        )
        .bind(trigger_id)
        .fetch_optional()
        .await?
        .ok_or(Error::NotFound)?;

        let agent_id: Uuid = row.try_get("agent_id")?;
        let sealed_secret: Vec<u8> = row.try_get("sealed_secret")?;
        let secret = self
            .key
            .open(&webhook_secret_aad(agent_id, trigger_id), &sealed_secret)?;
        verify_hmac_sha256(&secret, body, signature_header)?;

        let enabled: bool = row.try_get("enabled")?;
        if !enabled {
            return Ok(WebhookOutcome::Disabled);
        }

        let filter: WebhookFilter = serde_json::from_value(row.try_get("filter")?)?;
        if !filter.matches(headers, body)? {
            return Ok(WebhookOutcome::Filtered);
        }

        let authorization: CommandAuthorization =
            serde_json::from_value(row.try_get("command_authorization")?)?;
        let payload: Value = row.try_get("payload")?;
        let authority: String = row.try_get("authority")?;
        let scopes_value: Value = row.try_get("scopes")?;
        let request_id = Uuid::new_v5(&trigger_id, delivery_id.as_bytes());

        let mut tx = self.database.begin().await?;
        let receipt = self
            .enqueue_trigger_command(
                &mut tx,
                agent_id,
                request_id,
                &authorization,
                &payload,
                &authority,
                &scopes_value,
            )
            .await?;
        tx.commit().await?;
        Ok(WebhookOutcome::Accepted(receipt))
    }

    #[allow(clippy::too_many_arguments)]
    async fn enqueue_trigger_command(
        &self,
        tx: &mut crate::store::database::Transaction,
        agent_id: Uuid,
        request_id: Uuid,
        authorization: &CommandAuthorization,
        payload: &Value,
        authority: &str,
        scopes_value: &Value,
    ) -> Result<CommandReceipt> {
        let submission = CommandSubmission {
            request_id,
            authorization: authorization.clone(),
            command: payload.clone(),
        };
        let content = serde_json::to_vec(&submission)?;
        let digest = Sha256::digest(&content).to_vec();
        let aad = command_aad(agent_id, request_id);
        let sealed = self.key.seal(&aad, &content)?;

        let (grant_id, grant_version) = match authorization {
            CommandAuthorization::Owner => (None, None),
            CommandAuthorization::Grant { id, version } => (Some(*id), Some(*version)),
        };

        let inserted = query(
            tx.executor(),
            "INSERT INTO gesang_commands(request_id,agent_id,grant_id,grant_version,content_digest,sealed_command,requirements,authority) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(request_id) DO NOTHING RETURNING *",
        )
        .bind(request_id)
        .bind(agent_id)
        .bind(grant_id)
        .bind(grant_version)
        .bind(&digest)
        .bind(sealed)
        .bind(scopes_value)
        .bind(authority)
        .fetch_optional()
        .await?;

        let row = match inserted {
            Some(row) => row,
            None => {
                query(
                    tx.executor(),
                    "SELECT * FROM gesang_commands WHERE request_id=$1",
                )
                .bind(request_id)
                .fetch_one()
                .await?
            }
        };

        if row.try_get::<Uuid, _>("agent_id")? != agent_id
            || row.try_get::<Vec<u8>, _>("content_digest")? != digest
        {
            return Err(Error::RequestConflict);
        }

        clear_idle_in_tx(tx, agent_id).await?;
        schedule(&mut tx.coordination(), agent_id, None).await?;
        self.read_receipt(&row)
    }

    /// Updates continuous idle tracking for an agent based on observed engine wake activity.
    pub(crate) async fn record_wake_activity(&self, agent_id: Uuid, active: bool) -> Result<()> {
        let mut tx = self.database.begin().await?;
        set_idle_in_tx(&mut tx, agent_id, active).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Clears the continuous idle timestamp for `agent_id`.
    pub(crate) async fn clear_idle(&self, agent_id: Uuid) -> Result<()> {
        let mut tx = self.database.begin().await?;
        clear_idle_in_tx(&mut tx, agent_id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Returns one candidate agent whose active runtime has been continuously idle past `idle_after`
    /// with no pending commands and no wake or schedule due within `safety_window`.
    pub(crate) async fn next_idle_candidate(
        &self,
        idle_after: SignedDuration,
        safety_window: SignedDuration,
    ) -> Result<Option<Uuid>> {
        positive_duration(idle_after)?;
        positive_duration(safety_window)?;
        let observed_now = query(
            self.database.executor(),
            statement!("SELECT ", clock, " AS now"),
        )
        .fetch_one()
        .await?
        .timestamp("now")?;
        let idle_cutoff = observed_now
            .checked_sub(idle_after)
            .map_err(|_| Error::InvalidCommand("idle cutoff exceeds timestamp range".into()))?;
        let safety_horizon = observed_now
            .checked_add(safety_window)
            .map_err(|_| Error::InvalidCommand("safety window exceeds timestamp range".into()))?;

        let row = query(
            self.database.executor(),
            "SELECT a.id FROM gesang_agents a JOIN gesang_instance_intents i ON i.id=a.runtime_id AND i.agent_id=a.id AND i.generation=a.generation WHERE a.runtime_id IS NOT NULL AND i.phase='ready' AND a.idle_since IS NOT NULL AND a.idle_since<=$1 AND NOT EXISTS(SELECT 1 FROM gesang_commands c WHERE c.agent_id=a.id AND c.state='pending') AND NOT EXISTS(SELECT 1 FROM gesang_wakes w WHERE w.agent_id=a.id AND w.due_at<=$2) AND NOT EXISTS(SELECT 1 FROM gesang_schedules s WHERE s.agent_id=a.id AND s.enabled=$3 AND s.next_fire_at<=$2) ORDER BY a.idle_since,a.id LIMIT 1",
        )
        .bind_timestamp(idle_cutoff)
        .bind_timestamp(safety_horizon)
        .bind(true)
        .fetch_optional()
        .await?;
        row.map(|row| row.try_get::<Uuid, _>("id"))
            .transpose()
            .map_err(Into::into)
    }

    /// Re-verifies inside an admission lock that `agent_id` still satisfies idle reclamation rules.
    pub(crate) async fn is_idle_reclaim_eligible(
        &self,
        agent_id: Uuid,
        idle_after: SignedDuration,
        safety_window: SignedDuration,
    ) -> Result<bool> {
        positive_duration(idle_after)?;
        positive_duration(safety_window)?;
        let observed_now = query(
            self.database.executor(),
            statement!("SELECT ", clock, " AS now"),
        )
        .fetch_one()
        .await?
        .timestamp("now")?;
        let idle_cutoff = observed_now
            .checked_sub(idle_after)
            .map_err(|_| Error::InvalidCommand("idle cutoff exceeds timestamp range".into()))?;
        let safety_horizon = observed_now
            .checked_add(safety_window)
            .map_err(|_| Error::InvalidCommand("safety window exceeds timestamp range".into()))?;

        let row = query(
            self.database.executor(),
            "SELECT EXISTS(SELECT 1 FROM gesang_agents a JOIN gesang_instance_intents i ON i.id=a.runtime_id AND i.agent_id=a.id AND i.generation=a.generation WHERE a.id=$1 AND a.runtime_id IS NOT NULL AND i.phase='ready' AND a.idle_since IS NOT NULL AND a.idle_since<=$2 AND NOT EXISTS(SELECT 1 FROM gesang_commands c WHERE c.agent_id=a.id AND c.state='pending') AND NOT EXISTS(SELECT 1 FROM gesang_wakes w WHERE w.agent_id=a.id AND w.due_at<=$3) AND NOT EXISTS(SELECT 1 FROM gesang_schedules s WHERE s.agent_id=a.id AND s.enabled=$4 AND s.next_fire_at<=$3)) AS eligible",
        )
        .bind(agent_id)
        .bind_timestamp(idle_cutoff)
        .bind_timestamp(safety_horizon)
        .bind(true)
        .fetch_one()
        .await?;
        row.try_get::<bool, _>("eligible").map_err(Into::into)
    }
}

pub(crate) async fn clear_idle_in_tx(
    tx: &mut crate::store::database::Transaction,
    agent_id: Uuid,
) -> Result<()> {
    query(
        tx.executor(),
        "UPDATE gesang_agents SET idle_since=NULL WHERE id=$1 AND idle_since IS NOT NULL",
    )
    .bind(agent_id)
    .execute()
    .await?;
    Ok(())
}

pub(crate) async fn set_idle_in_tx(
    tx: &mut crate::store::database::Transaction,
    agent_id: Uuid,
    active: bool,
) -> Result<()> {
    if active {
        clear_idle_in_tx(tx, agent_id).await
    } else {
        query(
            tx.executor(),
            statement!(
                "UPDATE gesang_agents SET idle_since=COALESCE(idle_since,",
                clock,
                ") WHERE id=$1"
            ),
        )
        .bind(agent_id)
        .execute()
        .await?;
        Ok(())
    }
}

async fn validate_trigger_authority(
    tx: &mut crate::store::database::Transaction,
    agent_id: Uuid,
    authorization: &CommandAuthorization,
    requirements: &CommandRequirements,
) -> Result<&'static str> {
    match (authorization, requirements.authority) {
        (CommandAuthorization::Owner, RequiredAuthority::OwnerControl)
            if requirements.scopes.is_empty() =>
        {
            Ok("owner")
        }
        (CommandAuthorization::Grant { id, version }, RequiredAuthority::TaskGrant) => {
            let row = query(
                tx.executor(),
                statement!(
                    "SELECT * FROM gesang_grants WHERE id=$1 AND agent_id=$2 AND version=$3 AND purpose='task' AND revoked_at IS NULL",
                    [" FOR SHARE", ""]
                ),
            )
            .bind(id)
            .bind(agent_id)
            .bind(version)
            .fetch_optional()
            .await?
            .ok_or(Error::Forbidden)?;
            check_scopes(&read_grant(&row)?, &requirements.scopes)?;
            Ok("grant")
        }
        _ => Err(Error::Forbidden),
    }
}

fn read_schedule(row: &Row) -> Result<Schedule> {
    Ok(Schedule {
        id: row.try_get("id")?,
        agent_id: row.try_get("agent_id")?,
        owner_id: row.try_get("owner_id")?,
        name: row.try_get("name")?,
        spec: serde_json::from_value(row.try_get("spec")?)?,
        authorization: serde_json::from_value(row.try_get("command_authorization")?)?,
        payload: row.try_get("payload")?,
        enabled: row.try_get("enabled")?,
        next_fire_at: row.timestamp("next_fire_at")?,
        last_fired_at: row.optional_timestamp("last_fired_at")?,
        last_request_id: row.try_get("last_request_id")?,
        fire_count: row.try_get("fire_count")?,
        created_at: row.timestamp("created_at")?,
        updated_at: row.timestamp("updated_at")?,
    })
}

fn read_webhook_trigger(row: &Row) -> Result<WebhookTrigger> {
    Ok(WebhookTrigger {
        id: row.try_get("id")?,
        agent_id: row.try_get("agent_id")?,
        owner_id: row.try_get("owner_id")?,
        name: row.try_get("name")?,
        filter: serde_json::from_value(row.try_get("filter")?)?,
        authorization: serde_json::from_value(row.try_get("command_authorization")?)?,
        payload: row.try_get("payload")?,
        enabled: row.try_get("enabled")?,
        created_at: row.timestamp("created_at")?,
        updated_at: row.timestamp("updated_at")?,
    })
}

fn webhook_secret_aad(agent_id: Uuid, trigger_id: Uuid) -> Vec<u8> {
    [
        b"gesang:webhook_secret:v1".as_slice(),
        agent_id.as_bytes(),
        trigger_id.as_bytes(),
    ]
    .concat()
}
