//! Incremental, read-only local transcript scanner with strict secret redaction before extraction.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Candidate durable rule extracted from repeated owner corrections.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateMemoryRule {
    /// Concise rule title.
    pub title: String,
    /// Redacted evidence body suitable for human ApprovalFreeze review.
    pub body: String,
}

/// Stale documentation or tech-debt clue discovered during session debugging.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TechDebtClue {
    /// One-line idea text ready for Quick Idea triage.
    pub raw_text: String,
}

/// Findings produced by one incremental scan pass.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanFindings {
    /// Number of newly scanned JSONL lines.
    pub lines_scanned: usize,
    /// Candidate global memory rules extracted after redaction.
    pub candidate_rules: Vec<CandidateMemoryRule>,
    /// Stale doc / tech-debt clues extracted after redaction.
    pub tech_debt_clues: Vec<TechDebtClue>,
}

/// Scrubs bearer tokens, common API key prefixes, `.env` assignments, and high-entropy secrets.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    redact_secrets_with_patterns(input, &[])
}

/// Scrubs secrets using both compiled-in baseline rules and extra Hub-pushed regex patterns.
#[must_use]
pub fn redact_secrets_with_patterns(input: &str, extra_patterns: &[String]) -> String {
    let mut out = Vec::new();
    for token in input.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        let is_high_entropy = token.len() >= 32
            && token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '=')
            && token.chars().any(|c| c.is_ascii_digit())
            && token.chars().any(|c| c.is_ascii_alphabetic());
        if token.starts_with("sk-")
            || token.starts_with("ghp_")
            || token.starts_with("gho_")
            || token.starts_with("ghs_")
            || token.starts_with("AKIA")
            || token.starts_with("xoxb-")
            || token.starts_with("xoxp-")
            || lower.starts_with("bearer_")
            || is_env_secret_assignment(token)
            || looks_like_bearer_value(out.last().map(String::as_str), token)
            || is_high_entropy
        {
            out.push("[REDACTED]".to_owned());
        } else {
            out.push(token.to_owned());
        }
    }
    let mut joined = out.join(" ");
    for pat in extra_patterns {
        if let Ok(re) = regex::RegexBuilder::new(pat).size_limit(256 * 1024).build() {
            joined = re.replace_all(&joined, "[REDACTED]").into_owned();
        }
    }
    joined
}

fn is_env_secret_assignment(token: &str) -> bool {
    let Some((k, v)) = token.split_once('=') else {
        return false;
    };
    let kl = k.to_ascii_lowercase();
    !v.is_empty()
        && (kl.contains("token")
            || kl.contains("secret")
            || kl.contains("password")
            || kl.contains("api_key")
            || kl.contains("apikey"))
}

fn looks_like_bearer_value(prev: Option<&str>, token: &str) -> bool {
    prev.is_some_and(|p| p.eq_ignore_ascii_case("bearer")) && token.len() >= 8
}

/// Incrementally scans a JSONL transcript starting at `byte_offset` (strictly read-only).
///
/// Returns `(new_byte_offset, findings)`. Running again with `new_byte_offset` produces zero
/// duplicate findings when no new lines have been appended.
pub fn scan_jsonl_incremental(
    path: &Path,
    byte_offset: u64,
) -> std::io::Result<(u64, ScanFindings)> {
    scan_jsonl_incremental_with_policy(path, byte_offset, &[], &[])
}

/// Incrementally scans a JSONL transcript with extra Hub-configured redaction patterns and
/// owner correction markers unioned with the compiled-in baseline.
pub fn scan_jsonl_incremental_with_policy(
    path: &Path,
    byte_offset: u64,
    extra_redaction_patterns: &[String],
    extra_correction_markers: &[String],
) -> std::io::Result<(u64, ScanFindings)> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if byte_offset >= file_len {
        return Ok((file_len, ScanFindings::default()));
    }
    file.seek(SeekFrom::Start(byte_offset))?;
    let mut buf = String::new();
    file.read_to_string(&mut buf)?;
    let new_offset = file_len;

    let mut findings = ScanFindings::default();
    let mut seen_corrections: Vec<String> = Vec::new();
    for line in buf.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        findings.lines_scanned += 1;
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let role = val
            .get("role")
            .or_else(|| val.get("type"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let text = val
            .get("text")
            .or_else(|| val.get("content"))
            .or_else(|| val.get("message").and_then(|m| m.get("content")))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if text.trim().is_empty() {
            continue;
        }
        // ALWAYS redact secrets BEFORE any rule/clue extraction!
        let safe_text = redact_secrets_with_patterns(text, extra_redaction_patterns);
        let lower = safe_text.to_ascii_lowercase();

        let is_user = role.eq_ignore_ascii_case("user") || role.eq_ignore_ascii_case("human");
        let has_en_correction = lower.contains("never ")
            || lower.contains("always ")
            || lower.contains("stop doing")
            || lower.contains("do not ");
        let has_cjk_correction = safe_text.contains("\u{4e25}\u{7981}")
            || safe_text.contains("\u{6c38}\u{8fdc}\u{4e0d}\u{8981}")
            || safe_text.contains("\u{5fc5}\u{987b}")
            || safe_text.contains("\u{8bb0}\u{4f4f}")
            || safe_text.contains("\u{4ee5}\u{540e}\u{90fd}")
            || safe_text.contains("\u{5207}\u{8bb0}");
        let has_extra_correction = extra_correction_markers.iter().any(|marker| {
            let m = marker.trim();
            !m.is_empty() && lower.contains(&m.to_ascii_lowercase())
        });
        if is_user
            && (has_en_correction || has_cjk_correction || has_extra_correction)
            && !seen_corrections.contains(&safe_text)
        {
            seen_corrections.push(safe_text.clone());
            let title: String = safe_text.chars().take(80).collect();
            findings.candidate_rules.push(CandidateMemoryRule {
                title,
                body: safe_text.clone(),
            });
        }

        let has_debt_clue = lower.contains("outdated doc")
            || lower.contains("stale doc")
            || lower.contains("tech debt")
            || lower.contains("todo:")
            || safe_text.contains("\u{6587}\u{6863}\u{8fc7}\u{65f6}")
            || safe_text.contains("\u{8bb0}\u{5f97}\u{6539}\u{6587}\u{6863}")
            || safe_text.contains("\u{6280}\u{672f}\u{503a}");
        if has_debt_clue {
            findings.tech_debt_clues.push(TechDebtClue {
                raw_text: safe_text,
            });
        }
    }

    Ok((new_offset, findings))
}

/// Scans all `.jsonl` files up to depth 3 inside `roots`, updating `cursors` idempotently.
pub fn scan_transcript_dirs(
    roots: &[std::path::PathBuf],
    cursors: &mut std::collections::BTreeMap<String, u64>,
) -> ScanFindings {
    scan_transcript_dirs_with_policy(roots, cursors, &[], &[])
}

/// Scans all `.jsonl` files up to depth 3 inside `roots` with extra policy patterns/markers.
pub fn scan_transcript_dirs_with_policy(
    roots: &[std::path::PathBuf],
    cursors: &mut std::collections::BTreeMap<String, u64>,
    extra_redaction_patterns: &[String],
    extra_correction_markers: &[String],
) -> ScanFindings {
    let mut aggregated = ScanFindings::default();
    let mut files = Vec::new();
    for root in roots {
        collect_jsonl_files(root, 3, &mut files);
    }
    files.sort();
    for path in files {
        let key = path.to_string_lossy().to_string();
        let prev = *cursors.get(&key).unwrap_or(&0);
        if let Ok((new_offset, f)) = scan_jsonl_incremental_with_policy(
            &path,
            prev,
            extra_redaction_patterns,
            extra_correction_markers,
        ) {
            cursors.insert(key, new_offset);
            aggregated.lines_scanned += f.lines_scanned;
            aggregated.candidate_rules.extend(f.candidate_rules);
            aggregated.tech_debt_clues.extend(f.tech_debt_clues);
        }
    }
    aggregated
}

fn collect_jsonl_files(dir: &Path, depth: usize, out: &mut Vec<std::path::PathBuf>) {
    if depth == 0 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl_files(&path, depth - 1, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            out.push(path);
        }
    }
}

/// Resolves configured transcript directories from `GESANG_TRANSCRIPT_DIRS` or `~/.claude/projects`.
#[must_use]
pub fn default_transcript_roots() -> Vec<std::path::PathBuf> {
    if let Ok(raw) = std::env::var("GESANG_TRANSCRIPT_DIRS") {
        let dirs: Vec<std::path::PathBuf> = std::env::split_paths(&raw)
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        if !dirs.is_empty() {
            return dirs;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let p = std::path::PathBuf::from(home)
            .join(".claude")
            .join("projects");
        if p.is_dir() {
            return vec![p];
        }
    }
    Vec::new()
}
