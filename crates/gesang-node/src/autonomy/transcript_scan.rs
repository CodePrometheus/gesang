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
    out.join(" ")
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
        let safe_text = redact_secrets(text);
        let lower = safe_text.to_ascii_lowercase();

        if (role.eq_ignore_ascii_case("user") || role.eq_ignore_ascii_case("human"))
            && (lower.contains("never ")
                || lower.contains("always ")
                || lower.contains("stop doing")
                || lower.contains("do not "))
            && !seen_corrections.contains(&safe_text)
        {
            seen_corrections.push(safe_text.clone());
            let title: String = safe_text.chars().take(80).collect();
            findings.candidate_rules.push(CandidateMemoryRule {
                title,
                body: safe_text.clone(),
            });
        }

        if lower.contains("outdated doc")
            || lower.contains("stale doc")
            || lower.contains("tech debt")
            || lower.contains("todo:")
        {
            findings.tech_debt_clues.push(TechDebtClue {
                raw_text: safe_text,
            });
        }
    }

    Ok((new_offset, findings))
}
