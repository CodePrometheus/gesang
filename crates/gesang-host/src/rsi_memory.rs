//! Deterministic, zero-LLM cross-node decision distillation into candidate global memories.

use std::collections::{BTreeMap, HashSet};

use gesang_api::{
    DistillMemoriesRequest, DistillMemoriesResponse, HubSseEventKind, MemoryCategory, MemoryStatus,
    ProposeMemoryRequest, PushNotificationKind,
};
use gesang_core::{Owner, SettledDecisionForRsi, Store};
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::{HubSseHub, PushDispatcher};

/// Default weekly budget for automatically distilled memory candidates per owner.
pub(crate) const DEFAULT_WEEKLY_CANDIDATE_CAP: u64 = 10;
const DEFAULT_LOOKBACK_HOURS: u64 = 24 * 7;
const MIN_RATIONALE_CHARS: usize = 8;
const BODY_DEDUP_JACCARD_THRESHOLD: f64 = 0.75;
const TITLE_SUPERSEDE_JACCARD_THRESHOLD: f64 = 0.55;

#[derive(Clone, Debug)]
struct DistilledPattern {
    category: MemoryCategory,
    scope: String,
    title: String,
    body: String,
    source_node_id: Option<Uuid>,
    source_session_id: Option<String>,
}

enum DedupDecision {
    Add,
    Update(Uuid),
    Skip,
}

/// Runs automatic cross-node decision distillation for a single owner.
pub(crate) async fn distill_for_owner(
    store: &Store,
    hub_sse: &HubSseHub,
    push_dispatcher: Option<&PushDispatcher>,
    owner: &Owner,
    req: &DistillMemoriesRequest,
    trigger_kind: &str,
) -> gesang_core::Result<DistillMemoriesResponse> {
    let now = Timestamp::now();
    let week_ago_micros = timestamp_micros(now - SignedDuration::from_hours(24 * 7));
    let lookback_hours = req
        .lookback_hours
        .unwrap_or(DEFAULT_LOOKBACK_HOURS)
        .clamp(1, 24 * 30);
    let fallback_since = timestamp_micros(now - SignedDuration::from_hours(lookback_hours as i64));

    let prev_watermark = store.last_rsi_watermark(owner).await?;
    let since_micros = prev_watermark.unwrap_or(fallback_since);
    let settled = store
        .list_settled_decisions_since(owner, since_micros)
        .await?;
    let decisions_scanned = settled.len() as u64;
    let new_watermark = settled
        .iter()
        .map(|d| d.resolved_at_micros)
        .max()
        .unwrap_or(since_micros);

    let used_this_week = store
        .weekly_rsi_candidates_used(owner, week_ago_micros)
        .await?;
    let weekly_budget = DEFAULT_WEEKLY_CANDIDATE_CAP.saturating_sub(used_this_week);
    let run_cap = req
        .max_candidates
        .unwrap_or(DEFAULT_WEEKLY_CANDIDATE_CAP)
        .clamp(1, DEFAULT_WEEKLY_CANDIDATE_CAP)
        .min(weekly_budget);

    let patterns = extract_patterns(&settled);
    let existing_candidates = store
        .list_memories(owner, Some(MemoryStatus::Candidate), None)
        .await?;
    let existing_approved = store
        .list_memories(owner, Some(MemoryStatus::Approved), None)
        .await?;

    let mut proposed = Vec::new();
    let mut skipped_duplicates = 0_u64;
    let mut seen_titles_in_run = HashSet::new();

    for pattern in patterns {
        if proposed.len() as u64 >= run_cap {
            break;
        }
        let norm_title = normalize_text(&pattern.title);
        if !seen_titles_in_run.insert(norm_title) {
            skipped_duplicates += 1;
            continue;
        }

        let search_hits = store
            .search_memories(owner, &pattern.title, 10)
            .await
            .unwrap_or_default();

        let decision = classify_dedup(
            &pattern,
            &existing_approved,
            &existing_candidates,
            &search_hits
                .into_iter()
                .map(|h| h.memory)
                .collect::<Vec<_>>(),
        );

        let supersedes_memory_id = match decision {
            DedupDecision::Skip => {
                skipped_duplicates += 1;
                continue;
            }
            DedupDecision::Add => None,
            DedupDecision::Update(old_id) => Some(old_id),
        };

        let prop_req = ProposeMemoryRequest {
            category: pattern.category,
            scope: Some(pattern.scope),
            title: pattern.title,
            body: pattern.body,
            source_session_id: pattern.source_session_id,
            supersedes_memory_id,
        };
        let resp = store
            .propose_memory(owner, pattern.source_node_id, &prop_req)
            .await?;

        if let Ok(data) = serde_json::to_value(&resp.decision) {
            hub_sse.publish(
                owner.id,
                HubSseEventKind::DecisionCreated,
                pattern.source_node_id,
                data,
            );
        }
        if let Some(dispatcher) = push_dispatcher {
            dispatcher.dispatch_hub_event(
                owner,
                PushNotificationKind::DecisionRequired,
                resp.decision.node_id,
                Some(resp.decision.decision_id),
                Some(resp.decision.session_id.clone()),
                None,
            );
        }
        proposed.push(resp);
    }

    let candidates_proposed = proposed.len() as u64;
    let run_id = store
        .record_rsi_run(
            owner,
            new_watermark,
            decisions_scanned,
            candidates_proposed,
            skipped_duplicates,
            trigger_kind,
        )
        .await?;
    let weekly_remaining = weekly_budget.saturating_sub(candidates_proposed);

    Ok(DistillMemoriesResponse {
        run_id,
        decisions_scanned,
        candidates_proposed,
        skipped_duplicates,
        weekly_remaining,
        watermark_micros: new_watermark,
        proposed,
    })
}

/// Runs a scheduled distillation pass across all owners with recent settled decisions.
pub async fn run_scheduled_rsi_distillation(
    store: &Store,
    hub_sse: &HubSseHub,
    push_dispatcher: Option<&PushDispatcher>,
) -> usize {
    let since = timestamp_micros(Timestamp::now() - SignedDuration::from_hours(24 * 7));
    let Ok(owners) = store.list_owners_with_recent_decisions(since).await else {
        return 0;
    };
    let req = DistillMemoriesRequest::default();
    let mut total_proposed = 0_usize;
    for owner in owners {
        if let Ok(resp) =
            distill_for_owner(store, hub_sse, push_dispatcher, &owner, &req, "scheduled").await
        {
            total_proposed += resp.candidates_proposed as usize;
        }
    }
    total_proposed
}

fn extract_patterns(decisions: &[SettledDecisionForRsi]) -> Vec<DistilledPattern> {
    let mut denial_groups: BTreeMap<String, Vec<&SettledDecisionForRsi>> = BTreeMap::new();
    let mut approval_groups: BTreeMap<String, Vec<&SettledDecisionForRsi>> = BTreeMap::new();
    let mut explicit_denials: Vec<&SettledDecisionForRsi> = Vec::new();

    for d in decisions {
        let key = pattern_key(d);
        if d.resolution.approved == Some(false)
            || d.resolution.option_id.as_deref() == Some("deny")
            || d.resolution.option_id.as_deref() == Some("reject")
        {
            denial_groups.entry(key).or_default().push(d);
            let rationale = d
                .resolution
                .free_text
                .as_deref()
                .or(d.resolution.reason.as_deref())
                .map(str::trim)
                .unwrap_or_default();
            if rationale.chars().count() >= MIN_RATIONALE_CHARS {
                explicit_denials.push(d);
            }
        } else if d.resolution.approved == Some(true)
            || d.resolution.option_id.is_some()
            || d.resolution
                .free_text
                .as_deref()
                .is_some_and(|t| t.trim().chars().count() >= MIN_RATIONALE_CHARS)
        {
            approval_groups.entry(key).or_default().push(d);
        }
    }

    let mut patterns = Vec::new();
    let multi_denial_keys: HashSet<String> = denial_groups
        .iter()
        .filter(|(_, g)| g.len() >= 2)
        .map(|(k, _)| k.clone())
        .collect();

    for (key, group) in denial_groups {
        if group.len() < 2 {
            continue;
        }
        let sample = group[group.len() - 1];
        let rationale = sample
            .resolution
            .free_text
            .as_deref()
            .or(sample.resolution.reason.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Repeated owner denial");
        let label = clean_label(&sample.title);
        patterns.push(DistilledPattern {
            category: MemoryCategory::Rule,
            scope: "global".to_owned(),
            title: truncate_chars(&format!("Avoid {label}"), 200),
            body: truncate_chars(
                &format!(
                    "Avoid pattern '{key}' (denied {} times across decisions). Latest rationale: {rationale}",
                    group.len()
                ),
                2000,
            ),
            source_node_id: sample.node_id,
            source_session_id: Some(sample.session_id.clone()),
        });
    }

    for sample in explicit_denials {
        let key = pattern_key(sample);
        if multi_denial_keys.contains(&key) {
            continue;
        }
        let rationale = sample
            .resolution
            .free_text
            .as_deref()
            .or(sample.resolution.reason.as_deref())
            .map(str::trim)
            .unwrap_or_default();
        let label = clean_label(&sample.title);
        patterns.push(DistilledPattern {
            category: MemoryCategory::Rule,
            scope: "global".to_owned(),
            title: truncate_chars(&format!("Avoid {label}"), 200),
            body: truncate_chars(&format!("Avoid pattern '{key}': {rationale}"), 2000),
            source_node_id: sample.node_id,
            source_session_id: Some(sample.session_id.clone()),
        });
    }

    for (key, group) in approval_groups {
        if group.len() < 2 {
            continue;
        }
        let sample = group[group.len() - 1];
        let label = clean_label(&sample.title);
        let guidance = sample
            .resolution
            .free_text
            .as_deref()
            .or(sample.resolution.option_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("approved");
        patterns.push(DistilledPattern {
            category: MemoryCategory::Preference,
            scope: "global".to_owned(),
            title: truncate_chars(&format!("Prefer {label}"), 200),
            body: truncate_chars(
                &format!(
                    "Recurring approved pattern '{key}' ({} occurrences). Preferred response: {guidance}",
                    group.len()
                ),
                2000,
            ),
            source_node_id: sample.node_id,
            source_session_id: Some(sample.session_id.clone()),
        });
    }

    patterns
}

fn classify_dedup(
    pattern: &DistilledPattern,
    approved: &[gesang_api::MemoryRecord],
    candidates: &[gesang_api::MemoryRecord],
    search_matches: &[gesang_api::MemoryRecord],
) -> DedupDecision {
    let target_title = normalize_text(&pattern.title);
    let target_title_tokens = tokenize(&pattern.title);
    let target_body_tokens = tokenize(&pattern.body);

    for existing in candidates
        .iter()
        .chain(approved.iter())
        .chain(search_matches.iter())
    {
        if normalize_text(&existing.title) == target_title {
            return DedupDecision::Skip;
        }
        let body_sim = jaccard(&target_body_tokens, &tokenize(&existing.body));
        if body_sim >= BODY_DEDUP_JACCARD_THRESHOLD {
            return DedupDecision::Skip;
        }
    }

    let mut best_supersede: Option<(f64, Uuid)> = None;
    for existing in approved.iter().chain(search_matches.iter()) {
        if existing.scope != pattern.scope {
            continue;
        }
        let title_sim = jaccard(&target_title_tokens, &tokenize(&existing.title));
        let body_sim = jaccard(&target_body_tokens, &tokenize(&existing.body));
        if title_sim >= TITLE_SUPERSEDE_JACCARD_THRESHOLD && body_sim < BODY_DEDUP_JACCARD_THRESHOLD
        {
            match best_supersede {
                Some((best, _)) if best >= title_sim => {}
                _ => best_supersede = Some((title_sim, existing.memory_id)),
            }
        }
    }

    match best_supersede {
        Some((_, id)) => DedupDecision::Update(id),
        None => DedupDecision::Add,
    }
}

fn pattern_key(d: &SettledDecisionForRsi) -> String {
    let raw = d
        .detail
        .get("command")
        .or_else(|| d.detail.get("toolInput").and_then(|v| v.get("command")))
        .or_else(|| d.detail.get("toolName"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&d.title);
    let tokens: Vec<String> = tokenize(raw).into_iter().take(6).collect();
    if tokens.is_empty() {
        d.kind.as_str().to_owned()
    } else {
        format!("{}:{}", d.kind.as_str(), tokens.join(" "))
    }
}

fn clean_label(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "repeated action".to_owned()
    } else {
        collapsed
    }
}

fn normalize_text(raw: &str) -> String {
    raw.split_whitespace()
        .map(|s| {
            s.chars()
                .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn tokenize(raw: &str) -> HashSet<String> {
    raw.split(|ch: char| !ch.is_alphanumeric() && ch != '-' && ch != '_')
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| s.len() >= 2)
        .collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    if union == 0.0 { 0.0 } else { inter / union }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

fn timestamp_micros(ts: Timestamp) -> i64 {
    ts.as_nanosecond().div_euclid(1_000) as i64
}
