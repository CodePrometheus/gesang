//! End-to-end tests for the Wave V1-4 autonomy flywheel:
//! 1. Review Council runs 3 lenses, applies consensus polish, and caps decision cards at <= 3.
//! 2. 5 small ideas batch into 1 repo dispatch while 1 large idea routes to an isolated worktree.
//! 3. Incremental transcript scanner redacts secrets completely, advances cursor idempotently,
//!    and extracts candidate memory rules and stale-doc clues.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::{future::Future, io::Write, pin::Pin};

use gesang_api::{QuickIdeaCategory, QuickIdeaRecord, QuickIdeaSize, QuickIdeaStatus};
use gesang_node::autonomy::{
    council::{
        CouncilDecisionCard, CouncilOption, LensFinding, ReviewLens, ReviewLensRunner,
        run_review_council,
    },
    transcript_scan::{redact_secrets, scan_jsonl_incremental},
    triage::{group_small_ideas, triage_quick_idea},
};
use jiff::Timestamp;
use uuid::Uuid;

struct MockCouncilRunner;

impl ReviewLensRunner for MockCouncilRunner {
    fn run_lens<'a>(
        &'a self,
        lens: ReviewLens,
        _title: &'a str,
        _body: &'a str,
    ) -> Pin<Box<dyn Future<Output = LensFinding> + Send + 'a>> {
        Box::pin(async move {
            match lens {
                ReviewLens::FailureAndSecurity => LensFinding {
                    lens,
                    consensus_notes: vec!["Validate webhook HMAC before parsing payload".into()],
                    tradeoffs: vec![
                        CouncilDecisionCard {
                            summary: "Session expiry window".into(),
                            context:
                                "Shorter windows reduce replay exposure; longer windows improve UX."
                                    .into(),
                            options: vec![
                                CouncilOption {
                                    option_id: "7d".into(),
                                    label: "7 days".into(),
                                    description: "Stricter security posture.".into(),
                                },
                                CouncilOption {
                                    option_id: "30d".into(),
                                    label: "30 days".into(),
                                    description: "Fewer sign-in prompts.".into(),
                                },
                            ],
                            recommended_option_id: "7d".into(),
                        },
                        CouncilDecisionCard {
                            summary: "Retry strategy on 5xx".into(),
                            context: "Exponential backoff avoids thundering herds.".into(),
                            options: vec![
                                CouncilOption {
                                    option_id: "exp".into(),
                                    label: "Exponential backoff".into(),
                                    description: "Up to 3 retries.".into(),
                                },
                                CouncilOption {
                                    option_id: "none".into(),
                                    label: "No automatic retry".into(),
                                    description: "Surface error immediately.".into(),
                                },
                            ],
                            recommended_option_id: "exp".into(),
                        },
                    ],
                },
                ReviewLens::SimplicityAndScope => LensFinding {
                    lens,
                    consensus_notes: vec![
                        "Reuse existing SQLite store instead of adding Redis".into(),
                    ],
                    tradeoffs: vec![CouncilDecisionCard {
                        summary: "Feature flag scope".into(),
                        context: "Global flag is simpler; per-node flag supports canarying.".into(),
                        options: vec![
                            CouncilOption {
                                option_id: "global".into(),
                                label: "Global toggle".into(),
                                description: "Minimal schema.".into(),
                            },
                            CouncilOption {
                                option_id: "per_node".into(),
                                label: "Per-node toggle".into(),
                                description: "Gradual rollout.".into(),
                            },
                        ],
                        recommended_option_id: "global".into(),
                    }],
                },
                ReviewLens::CodebaseGrounding => LensFinding {
                    lens,
                    consensus_notes: vec!["Match camelCase JSON wire contract".into()],
                    tradeoffs: vec![CouncilDecisionCard {
                        summary: "Extra 4th card that must be dropped".into(),
                        context: "Council caps human interruptions at 3 cards.".into(),
                        options: vec![
                            CouncilOption {
                                option_id: "a".into(),
                                label: "A".into(),
                                description: "A".into(),
                            },
                            CouncilOption {
                                option_id: "b".into(),
                                label: "B".into(),
                                description: "B".into(),
                            },
                        ],
                        recommended_option_id: "a".into(),
                    }],
                },
            }
        })
    }
}

fn make_idea(text: &str, repo: &str, size: QuickIdeaSize) -> QuickIdeaRecord {
    let now = Timestamp::now();
    QuickIdeaRecord {
        idea_id: Uuid::new_v4(),
        owner_id: Uuid::new_v4(),
        raw_text: text.into(),
        status: QuickIdeaStatus::QueuedSmall,
        repo_hint: Some(repo.into()),
        category: Some(QuickIdeaCategory::Bug),
        size_bucket: Some(size),
        batch_id: None,
        lineage_doc_id: None,
        session_id: None,
        proof_summary: None,
        created_at: now,
        updated_at: now,
    }
}

#[tokio::test]
async fn autonomy_flywheel_council_batching_and_transcript_redaction() {
    // 1. Review Council runs 3 lenses, applies consensus notes, and caps choices at <= 3.
    let synthesis = run_review_council(
        "Auth Spec",
        "# Auth Spec\nInitial design.",
        &MockCouncilRunner,
    )
    .await;
    assert_eq!(
        synthesis.revision_summary,
        "Review council consensus polish"
    );
    assert!(
        synthesis
            .polished_markdown
            .contains("## Review Council Consensus Notes")
    );
    assert!(synthesis.polished_markdown.contains("Failure & Security"));
    assert!(synthesis.polished_markdown.contains("Simplicity & Scope"));
    assert!(synthesis.polished_markdown.contains("Codebase Grounding"));
    assert_eq!(synthesis.decisions.len(), 3);

    // 2. Quick-idea triage & batching: 5 small ideas on same repo -> 1 batch; 1 large idea excluded.
    let small_triage = triage_quick_idea("Fix typo in Settings button", Some("gesang"));
    assert_eq!(small_triage.category, QuickIdeaCategory::Bug);
    assert_eq!(small_triage.size_bucket, QuickIdeaSize::Small);
    let large_triage = triage_quick_idea(
        "Migrate entire database architecture to multi-region oauth",
        Some("gesang"),
    );
    assert_eq!(large_triage.size_bucket, QuickIdeaSize::Large);

    let mut ideas = vec![
        make_idea("small 1", "gesang", QuickIdeaSize::Small),
        make_idea("small 2", "gesang", QuickIdeaSize::Small),
        make_idea("small 3", "gesang", QuickIdeaSize::Small),
        make_idea("small 4", "gesang", QuickIdeaSize::Small),
        make_idea("small 5", "gesang", QuickIdeaSize::Small),
        make_idea("large rewrite", "gesang", QuickIdeaSize::Large),
    ];
    let batches = group_small_ideas(&ideas, 5);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].0, "gesang");
    assert_eq!(batches[0].1.len(), 5);
    ideas.clear();

    // 3. Transcript scanner redacts secrets completely and advances cursor idempotently.
    let dir = std::env::temp_dir().join(format!("gesang-autonomy-scan-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let jsonl = dir.join("session.jsonl");
    let mut f = std::fs::File::create(&jsonl).unwrap();
    writeln!(
        f,
        "{}",
        serde_json::json!({
            "role": "user",
            "content": "Always run xtask check before pushing and never leak sk-test1234567890abcdef or ghp_secretTokenValue1234567890."
        })
    )
    .unwrap();
    writeln!(
        f,
        "{}",
        serde_json::json!({
            "role": "assistant",
            "content": "Found stale doc in README API_KEY=supersecretvalue123456"
        })
    )
    .unwrap();
    drop(f);

    let scrubbed = redact_secrets("Bearer my-super-secret-token-value sk-abc123");
    assert!(!scrubbed.contains("my-super-secret-token-value"));
    assert!(!scrubbed.contains("sk-abc123"));

    let (offset1, findings1) = scan_jsonl_incremental(&jsonl, 0).unwrap();
    assert_eq!(findings1.lines_scanned, 2);
    assert_eq!(findings1.candidate_rules.len(), 1);
    assert!(
        !findings1.candidate_rules[0]
            .body
            .contains("sk-test1234567890abcdef")
    );
    assert!(
        !findings1.candidate_rules[0]
            .body
            .contains("ghp_secretTokenValue1234567890")
    );
    assert!(findings1.candidate_rules[0].body.contains("[REDACTED]"));
    assert_eq!(findings1.tech_debt_clues.len(), 1);
    assert!(
        !findings1.tech_debt_clues[0]
            .raw_text
            .contains("supersecretvalue123456")
    );

    // Idempotent second run produces zero duplicates.
    let (offset2, findings2) = scan_jsonl_incremental(&jsonl, offset1).unwrap();
    assert_eq!(offset2, offset1);
    assert_eq!(findings2.lines_scanned, 0);
    assert!(findings2.candidate_rules.is_empty());
    assert!(findings2.tech_debt_clues.is_empty());
}
