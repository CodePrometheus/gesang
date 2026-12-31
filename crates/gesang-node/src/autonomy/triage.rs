//! Quick-Idea auto-triage and smart small-task batching (up to 5 per repo).

use std::collections::BTreeMap;

use gesang_api::{QuickIdeaCategory, QuickIdeaRecord, QuickIdeaSize};
use serde::{Deserialize, Serialize};

/// Result of triaging a raw one-line Quick Idea.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdeaTriageResult {
    /// Target repository hint (inferred or preserved).
    pub repo_hint: Option<String>,
    /// Classified category.
    pub category: QuickIdeaCategory,
    /// Size bucket controlling batch vs isolated worktree dispatch.
    pub size_bucket: QuickIdeaSize,
    /// Short readable title.
    pub title: String,
    /// Brief proposed plan outline.
    pub proposed_plan: String,
}

/// Classifies a raw one-line idea into category, size bucket, title, and plan outline.
#[must_use]
pub fn triage_quick_idea(raw_text: &str, repo_hint: Option<&str>) -> IdeaTriageResult {
    let trimmed = raw_text.trim();
    let lower = trimmed.to_ascii_lowercase();

    let category = if lower.contains("bug")
        || lower.contains("fix")
        || lower.contains("crash")
        || lower.contains("broken")
        || lower.contains("error")
        || trimmed.contains("\u{4fee}\u{590d}")
        || trimmed.contains("\u{62a5}\u{9519}")
        || trimmed.contains("\u{5d29}\u{6e83}")
    {
        QuickIdeaCategory::Bug
    } else if lower.contains("doc")
        || lower.contains("readme")
        || lower.contains("comment")
        || trimmed.contains("\u{6587}\u{6863}")
    {
        QuickIdeaCategory::Docs
    } else if lower.contains("refactor")
        || lower.contains("cleanup")
        || lower.contains("rename")
        || lower.contains("simplify")
        || trimmed.contains("\u{91cd}\u{6784}")
        || trimmed.contains("\u{6e05}\u{7406}")
    {
        QuickIdeaCategory::Refactor
    } else {
        QuickIdeaCategory::Feature
    };

    let is_large = lower.contains("rewrite")
        || lower.contains("migrate")
        || lower.contains("architecture")
        || lower.contains("redesign")
        || lower.contains("new system")
        || lower.contains("oauth")
        || lower.contains("multi-region")
        || trimmed.contains("\u{67b6}\u{6784}")
        || trimmed.contains("\u{8fc1}\u{79fb}")
        || trimmed.contains("\u{91cd}\u{5199}")
        || trimmed.chars().count() > 220;
    let size_bucket = if is_large {
        QuickIdeaSize::Large
    } else {
        QuickIdeaSize::Small
    };

    let title: String = trimmed.chars().take(72).collect();
    let proposed_plan = match size_bucket {
        QuickIdeaSize::Small => {
            format!(
                "Queue as a small {} task and batch with up to 5 items for the same repository.",
                category.as_str()
            )
        }
        QuickIdeaSize::Large => {
            format!(
                "Open an isolated worktree session with a spec and plan for this {} initiative.",
                category.as_str()
            )
        }
    };

    IdeaTriageResult {
        repo_hint: repo_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        category,
        size_bucket,
        title,
        proposed_plan,
    }
}

/// Groups small ideas by repository hint, capping each batch at `max_per_batch` (typically 5).
#[must_use]
pub fn group_small_ideas(
    ideas: &[QuickIdeaRecord],
    max_per_batch: usize,
) -> Vec<(String, Vec<QuickIdeaRecord>)> {
    let cap = max_per_batch.clamp(1, 5);
    let mut by_repo: BTreeMap<String, Vec<QuickIdeaRecord>> = BTreeMap::new();
    for idea in ideas {
        if idea.size_bucket == Some(QuickIdeaSize::Large) {
            continue;
        }
        let key = idea
            .repo_hint
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "default".to_owned());
        by_repo.entry(key).or_default().push(idea.clone());
    }
    let mut batches = Vec::new();
    for (repo, group) in by_repo {
        for chunk in group.chunks(cap) {
            batches.push((repo.clone(), chunk.to_vec()));
        }
    }
    batches
}
