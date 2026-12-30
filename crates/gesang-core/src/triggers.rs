//! Durable 7x24 schedules, HMAC-SHA256 webhook verification, and declarative pre-filters.

use std::collections::BTreeMap;

use gesang_api::{CommandAuthorization, CommandReceipt};
use hmac::{Hmac, KeyInit, Mac};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use uuid::Uuid;

use crate::{Error, Result, ScheduleSpec};

type HmacSha256 = Hmac<Sha256>;

/// Persisted 7x24 recurring schedule bound to one agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    /// Stable schedule identifier.
    pub id: Uuid,
    /// Target agent woken and commanded when the schedule fires.
    pub agent_id: Uuid,
    /// Authenticated platform owner that owns this schedule.
    pub owner_id: Uuid,
    /// Stable unique name within the agent scope.
    pub name: String,
    /// Cron or fixed-interval recurrence specification.
    pub spec: ScheduleSpec,
    /// Authorization attached to each scheduled command submission.
    pub authorization: CommandAuthorization,
    /// Validated command payload submitted on each fire.
    pub payload: Value,
    /// Whether this schedule is currently active.
    pub enabled: bool,
    /// Next UTC timestamp at which the schedule is due.
    pub next_fire_at: Timestamp,
    /// Most recent fire timestamp, if the schedule has fired at least once.
    pub last_fired_at: Option<Timestamp>,
    /// Deterministic request identifier of the most recent scheduled fire.
    pub last_request_id: Option<Uuid>,
    /// Number of completed fire transitions.
    pub fire_count: i64,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last update timestamp.
    pub updated_at: Timestamp,
}

/// Input specification to create or update a durable 7x24 schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleDefinition {
    /// Stable unique name within the agent scope.
    pub name: String,
    /// Cron or fixed-interval recurrence specification.
    pub spec: ScheduleSpec,
    /// Authorization attached to each scheduled command submission.
    pub authorization: CommandAuthorization,
    /// Command payload submitted when due.
    pub payload: Value,
    /// Whether the schedule starts enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Declarative pre-filter evaluated in the control plane before waking a workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookFilter {
    /// Required HTTP headers (header names matched case-insensitively; values exact).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Required JSON payload field predicates (all must match).
    #[serde(default)]
    pub json_rules: Vec<JsonFieldRule>,
}

impl WebhookFilter {
    /// Validates all filter predicates before persistence.
    pub fn validate(&self) -> Result<()> {
        for name in self.headers.keys() {
            if name.trim().is_empty() {
                return Err(Error::InvalidCommand(
                    "webhook header filter name cannot be empty".into(),
                ));
            }
        }
        for rule in &self.json_rules {
            if rule.path.is_empty() || rule.path.split('.').any(str::is_empty) {
                return Err(Error::InvalidCommand(format!(
                    "invalid webhook JSON path '{}'",
                    rule.path
                )));
            }
            if let JsonMatchCondition::In { values } = &rule.condition
                && values.is_empty()
            {
                return Err(Error::InvalidCommand(
                    "webhook 'in' predicate must contain at least one value".into(),
                ));
            }
        }
        Ok(())
    }

    /// Evaluates whether an incoming webhook request matches every configured rule.
    ///
    /// Noise events return `Ok(false)` so the control plane can drop them without waking
    /// the execution workspace.
    pub fn matches(&self, headers: &BTreeMap<String, String>, body: &[u8]) -> Result<bool> {
        for (expected_name, expected_value) in &self.headers {
            let matched = headers.iter().any(|(actual_name, actual_value)| {
                actual_name.eq_ignore_ascii_case(expected_name) && actual_value == expected_value
            });
            if !matched {
                return Ok(false);
            }
        }

        if self.json_rules.is_empty() {
            return Ok(true);
        }

        let payload: Value = serde_json::from_slice(body).map_err(|_| {
            Error::InvalidCommand(
                "webhook payload must be valid JSON when jsonRules are set".into(),
            )
        })?;

        for rule in &self.json_rules {
            let resolved = resolve_json_path(&payload, &rule.path);
            let matched = match (&rule.condition, resolved) {
                (JsonMatchCondition::Exists, Some(_)) => true,
                (JsonMatchCondition::Exists, None) => false,
                (JsonMatchCondition::Equals { value }, Some(actual)) => actual == value,
                (JsonMatchCondition::Equals { .. }, None) => false,
                (JsonMatchCondition::In { values }, Some(actual)) => {
                    values.iter().any(|candidate| candidate == actual)
                }
                (JsonMatchCondition::In { .. }, None) => false,
            };
            if !matched {
                return Ok(false);
            }
        }

        Ok(true)
    }
}

/// Single predicate over a dot-separated JSON path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JsonFieldRule {
    /// Dot-separated path into the JSON payload (supports numeric array indices).
    pub path: String,
    /// Condition that the resolved JSON value must satisfy.
    pub condition: JsonMatchCondition,
}

/// Predicate condition for [`JsonFieldRule`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum JsonMatchCondition {
    /// Field must exist at the resolved path.
    Exists,
    /// Resolved field value must equal `value` exactly.
    Equals {
        /// Expected JSON value.
        value: Value,
    },
    /// Resolved field value must match at least one element in `values`.
    In {
        /// Allowed JSON values.
        values: Vec<Value>,
    },
}

/// Persisted webhook trigger metadata (the HMAC signing secret is never returned).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookTrigger {
    /// Stable webhook trigger identifier.
    pub id: Uuid,
    /// Target agent woken and commanded on matching deliveries.
    pub agent_id: Uuid,
    /// Authenticated platform owner that owns this trigger.
    pub owner_id: Uuid,
    /// Stable unique name within the agent scope.
    pub name: String,
    /// Declarative pre-filter evaluated before waking the workspace.
    pub filter: WebhookFilter,
    /// Authorization attached to each admitted command submission.
    pub authorization: CommandAuthorization,
    /// Validated command payload submitted on match.
    pub payload: Value,
    /// Whether this trigger accepts incoming deliveries.
    pub enabled: bool,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last update timestamp.
    pub updated_at: Timestamp,
}

/// Input specification to create a durable webhook trigger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookTriggerDefinition {
    /// Stable unique name within the agent scope.
    pub name: String,
    /// Non-empty shared secret used to verify incoming HMAC-SHA256 signatures.
    pub secret: String,
    /// Declarative pre-filter evaluated before waking the workspace.
    #[serde(default)]
    pub filter: WebhookFilter,
    /// Authorization attached to each admitted command submission.
    pub authorization: CommandAuthorization,
    /// Command payload submitted when a delivery passes signature and pre-filter checks.
    pub payload: Value,
    /// Whether the trigger starts enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Result of ingesting an external webhook delivery in the control plane.
#[derive(Clone, Debug, PartialEq)]
pub enum WebhookOutcome {
    /// Signature and pre-filter passed; command was enqueued (or deduplicated) and wake scheduled.
    Accepted(CommandReceipt),
    /// Signature was valid, but pre-filter rejected the event as noise without waking.
    Filtered,
    /// Trigger exists but is disabled; delivery was ignored without waking.
    Disabled,
}

/// Derives the deterministic idempotent command request identifier for one scheduled slot.
///
/// Aligns `scheduled_for` to microsecond precision so IDs stay identical before and after
/// SQLite round-tripping on platforms whose clocks report sub-microsecond nanoseconds.
pub fn schedule_fire_request_id(schedule_id: Uuid, scheduled_for: Timestamp) -> Uuid {
    let aligned_nanos = scheduled_for.as_nanosecond().div_euclid(1_000) * 1_000;
    Uuid::new_v5(&schedule_id, format!("fire:{aligned_nanos}").as_bytes())
}

/// Verifies an HMAC-SHA256 signature header (raw hex or `sha256=<hex>`) in constant time.
pub fn verify_hmac_sha256(secret: &[u8], body: &[u8], signature_header: &str) -> Result<()> {
    let hex_part = signature_header
        .trim()
        .strip_prefix("sha256=")
        .unwrap_or_else(|| signature_header.trim());
    let expected_mac = decode_hex_32(hex_part).ok_or(Error::Forbidden)?;
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| Error::InvalidCommand("invalid HMAC key".into()))?;
    mac.update(body);
    mac.verify_slice(&expected_mac)
        .map_err(|_| Error::Forbidden)
}

/// Computes a lowercase `sha256=<hex>` HMAC-SHA256 signature for `body` under `secret`.
pub fn sign_hmac_sha256(secret: &[u8], body: &[u8]) -> Result<String> {
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| Error::InvalidCommand("invalid HMAC key".into()))?;
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    let mut out = String::with_capacity(7 + bytes.len() * 2);
    out.push_str("sha256=");
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0_u8; 32];
    let bytes = hex.as_bytes();
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn resolve_json_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    for segment in path.split('.') {
        match current {
            Value::Object(map) => {
                current = map.get(segment)?;
            }
            Value::Array(items) => {
                let index: usize = segment.parse().ok()?;
                current = items.get(index)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hmac_verification_accepts_valid_and_rejects_tampered() {
        let secret = b"top-secret-key";
        let body = br#"{"action":"opened","number":42}"#;
        let sig = sign_hmac_sha256(secret, body).unwrap();
        assert!(verify_hmac_sha256(secret, body, &sig).is_ok());
        assert!(verify_hmac_sha256(secret, body, sig.strip_prefix("sha256=").unwrap()).is_ok());

        assert!(matches!(
            verify_hmac_sha256(b"wrong-secret", body, &sig),
            Err(Error::Forbidden)
        ));
        assert!(matches!(
            verify_hmac_sha256(secret, b"tampered", &sig),
            Err(Error::Forbidden)
        ));
        assert!(matches!(
            verify_hmac_sha256(secret, body, "not-hex"),
            Err(Error::Forbidden)
        ));
    }

    #[test]
    fn webhook_filter_evaluates_headers_and_json_predicates() {
        let filter = WebhookFilter {
            headers: BTreeMap::from([("X-GitHub-Event".into(), "issues".into())]),
            json_rules: vec![
                JsonFieldRule {
                    path: "action".into(),
                    condition: JsonMatchCondition::In {
                        values: vec![json!("opened"), json!("reopened")],
                    },
                },
                JsonFieldRule {
                    path: "issue.user.login".into(),
                    condition: JsonMatchCondition::Exists,
                },
                JsonFieldRule {
                    path: "repository.private".into(),
                    condition: JsonMatchCondition::Equals { value: json!(true) },
                },
            ],
        };
        assert!(filter.validate().is_ok());

        let matching_headers = BTreeMap::from([("x-github-event".into(), "issues".into())]);
        let matching_body = serde_json::to_vec(&json!({
            "action": "opened",
            "issue": { "user": { "login": "alice" } },
            "repository": { "private": true }
        }))
        .unwrap();
        assert!(filter.matches(&matching_headers, &matching_body).unwrap());

        // Noise header drops event.
        let wrong_headers = BTreeMap::from([("x-github-event".into(), "ping".into())]);
        assert!(!filter.matches(&wrong_headers, &matching_body).unwrap());

        // Noise action drops event.
        let noise_body = serde_json::to_vec(&json!({
            "action": "labeled",
            "issue": { "user": { "login": "alice" } },
            "repository": { "private": true }
        }))
        .unwrap();
        assert!(!filter.matches(&matching_headers, &noise_body).unwrap());
    }

    #[test]
    fn schedule_fire_request_id_normalizes_to_microseconds() {
        let schedule_id = Uuid::new_v4();
        let with_nanos = Timestamp::from_nanosecond(1_735_689_600_123_456_789).unwrap();
        let aligned = Timestamp::from_nanosecond(1_735_689_600_123_456_000).unwrap();
        assert_eq!(
            schedule_fire_request_id(schedule_id, with_nanos),
            schedule_fire_request_id(schedule_id, aligned)
        );
    }
}
