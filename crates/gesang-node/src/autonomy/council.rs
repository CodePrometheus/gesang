//! Heterogeneous multi-model Review Council running 3 focused lenses on a Lineage document.

use std::{future::Future, pin::Pin};

use serde::{Deserialize, Serialize};

/// The 3 focused review perspectives executed by the council.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewLens {
    /// Failure modes, race conditions, trust boundaries, data loss risks.
    FailureAndSecurity,
    /// Unnecessary complexity, YAGNI cuts, simpler existing primitives.
    SimplicityAndScope,
    /// Mismatches against actual repository types, routes, or migrations.
    CodebaseGrounding,
}

impl ReviewLens {
    /// All three lenses in deterministic order.
    pub const ALL: [Self; 3] = [
        Self::FailureAndSecurity,
        Self::SimplicityAndScope,
        Self::CodebaseGrounding,
    ];

    /// Human-readable lens label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::FailureAndSecurity => "Failure & Security",
            Self::SimplicityAndScope => "Simplicity & Scope",
            Self::CodebaseGrounding => "Codebase Grounding",
        }
    }
}

/// Output produced by one review lens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LensFinding {
    /// Lens that emitted these findings.
    pub lens: ReviewLens,
    /// Non-controversial factual/clarity fixes safe to auto-apply.
    pub consensus_notes: Vec<String>,
    /// Genuine architectural trade-offs requiring owner confirmation.
    pub tradeoffs: Vec<CouncilDecisionCard>,
}

/// Option inside a compressed Review Council multiple-choice decision card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CouncilOption {
    /// Stable option identifier.
    pub option_id: String,
    /// Concise human-readable choice label.
    pub label: String,
    /// Short trade-off explanation.
    pub description: String,
}

/// High-signal multiple-choice question emitted by the council (at most 3 per run).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CouncilDecisionCard {
    /// Human-readable question summary.
    pub summary: String,
    /// Pro/con context aggregated across lenses.
    pub context: String,
    /// 2-3 concrete options.
    pub options: Vec<CouncilOption>,
    /// Recommended option identifier.
    pub recommended_option_id: String,
}

/// Merged outcome of all 3 review lenses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CouncilSynthesis {
    /// Draft document with consensus polish appended in a Decision Log / Notes section.
    pub polished_markdown: String,
    /// Concise revision summary.
    pub revision_summary: String,
    /// At most 3 high-signal multiple-choice decision cards.
    pub decisions: Vec<CouncilDecisionCard>,
    /// Local CLI providers detected on this machine (e.g. `claude`, `codex`, `gemini`).
    pub detected_providers: Vec<String>,
}

/// Pluggable runner trait so production invokes allowlisted local CLIs and tests stay deterministic.
pub trait ReviewLensRunner: Send + Sync {
    /// Runs a single review lens against `body_markdown`.
    fn run_lens<'a>(
        &'a self,
        lens: ReviewLens,
        title: &'a str,
        body_markdown: &'a str,
    ) -> Pin<Box<dyn Future<Output = LensFinding> + Send + 'a>>;
}

/// Detects locally installed reasoning CLIs without invoking a shell.
#[must_use]
pub fn detect_local_cli_providers() -> Vec<String> {
    let candidates = ["claude", "codex", "gemini"];
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    let mut found = Vec::new();
    for name in candidates {
        if std::env::split_paths(&path_var).any(|dir| dir.join(name).is_file()) {
            found.push(name.to_owned());
        }
    }
    found
}

/// Executes all 3 review lenses, applies consensus polish, and caps choice cards at 3.
pub async fn run_review_council(
    title: &str,
    body_markdown: &str,
    runner: &dyn ReviewLensRunner,
) -> CouncilSynthesis {
    let detected_providers = detect_local_cli_providers();
    let (f1, f2, f3) = tokio::join!(
        runner.run_lens(ReviewLens::FailureAndSecurity, title, body_markdown),
        runner.run_lens(ReviewLens::SimplicityAndScope, title, body_markdown),
        runner.run_lens(ReviewLens::CodebaseGrounding, title, body_markdown),
    );
    let mut consensus_notes = Vec::new();
    let mut decisions = Vec::new();
    for finding in [f1, f2, f3] {
        for note in finding.consensus_notes {
            let trimmed = note.trim();
            if !trimmed.is_empty() && !consensus_notes.contains(&trimmed.to_owned()) {
                consensus_notes.push(format!("- [{}] {}", finding.lens.label(), trimmed));
            }
        }
        for card in finding.tradeoffs {
            if decisions.len() >= 3 {
                break;
            }
            decisions.push(card);
        }
    }

    let mut polished_markdown = body_markdown.trim_end().to_owned();
    if !consensus_notes.is_empty() {
        polished_markdown.push_str("\n\n## Review Council Consensus Notes\n");
        for line in &consensus_notes {
            polished_markdown.push_str(line);
            polished_markdown.push('\n');
        }
    }

    CouncilSynthesis {
        polished_markdown,
        revision_summary: "Review council consensus polish".to_owned(),
        decisions,
        detected_providers,
    }
}
