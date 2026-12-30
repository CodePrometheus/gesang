//! Deterministic Markdown heading tree parser, section slicer, and unified diff helper.

use std::collections::{HashMap, HashSet};

use gesang_api::{LineageRevisionDiff, LineageSectionDiffEntry, LineageSectionSummary};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Parsed section metadata backed by 1-based line numbers into the source document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedLineageSection {
    /// Summary fields exposed over the API.
    pub summary: LineageSectionSummary,
}

/// Estimates token count for mixed English/CJK prose using `ceil(char_count / 3.5)`.
pub fn estimate_tokens(text: &str) -> u32 {
    let chars = text.chars().count();
    if chars == 0 {
        return 0;
    }
    ((chars as f64) / 3.5).ceil() as u32
}

/// Computes a lowercase hex SHA-256 digest for normalized section text (LF, trimmed trailing WS).
pub fn section_sha256(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let mut hasher = Sha256::new();
    hasher.update(normalized.trim_end().as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Produces a deterministic URL-safe slug preserving ASCII alphanumerics and CJK words.
fn slugify_heading(title: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in title.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if ch.is_alphanumeric() {
            // Preserve readable Unicode (e.g., CJK) characters.
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "section".to_owned()
    } else {
        out
    }
}

/// Parses fenced code block markers (` ``` ` or `~~~`) at line start.
fn parse_fence_marker(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count >= 3 {
        Some((first, count))
    } else {
        None
    }
}

/// Parses ATX headings (`#`, `##`, `###`, `####`) outside fenced code blocks.
fn parse_heading(line: &str) -> Option<(u8, String)> {
    let bytes = line.as_bytes();
    let mut hashes = 0usize;
    while hashes < bytes.len() && bytes[hashes] == b'#' {
        hashes += 1;
    }
    if !(1..=4).contains(&hashes) {
        return None;
    }
    if hashes < bytes.len() && bytes[hashes] != b' ' && bytes[hashes] != b'\t' {
        return None;
    }
    let rest = line[hashes..].trim();
    // Strip optional closing ATX hashes preceded by whitespace.
    let title = rest.trim_end_matches('#').trim_end().to_owned();
    let final_title = if title.is_empty() {
        rest.to_owned()
    } else {
        title
    };
    Some((hashes as u8, final_title))
}

/// Splits Markdown into normalized LF lines without discarding empty lines inside the document.
fn split_lines(markdown: &str) -> Vec<&str> {
    if markdown.is_empty() {
        return Vec::new();
    }
    markdown
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .collect()
}

/// Deterministically parses any Markdown document into ordered `#`..`####` sections.
///
/// Fenced code blocks (` ``` ` and `~~~`) are respected so `# comments` inside shell/Python
/// code blocks are never misparsed as headings. Non-empty prose before the first heading is
/// emitted as a synthetic `"preamble"` section with `heading_level == 0`.
pub fn parse_markdown_sections(markdown: &str) -> Vec<LineageSectionSummary> {
    let lines = split_lines(markdown);
    if lines.is_empty() {
        return Vec::new();
    }

    let mut active_fence: Option<(char, usize)> = None;
    let mut raw_headings: Vec<(usize, u8, String)> = Vec::new(); // (0-based line index, level, title)

    for (idx, line) in lines.iter().enumerate() {
        if let Some((fence_ch, fence_len)) = active_fence {
            if let Some((ch, len)) = parse_fence_marker(line)
                && ch == fence_ch
                && len >= fence_len
            {
                active_fence = None;
            }
            continue;
        }
        if let Some(fence) = parse_fence_marker(line) {
            active_fence = Some(fence);
            continue;
        }
        if let Some((level, title)) = parse_heading(line) {
            raw_headings.push((idx, level, title));
        }
    }

    let total_lines = lines.len();
    let mut slug_counts: HashMap<String, usize> = HashMap::new();
    let mut next_unique_slug = |base: &str| -> String {
        let count = slug_counts.entry(base.to_owned()).or_insert(0);
        *count += 1;
        if *count == 1 {
            base.to_owned()
        } else {
            format!("{base}-{count}")
        }
    };

    let mut sections: Vec<LineageSectionSummary> = Vec::new();
    let first_heading_line = raw_headings.first().map(|h| h.0).unwrap_or(total_lines);
    if first_heading_line > 0 {
        let preamble_slice = lines[..first_heading_line].join("\n");
        if !preamble_slice.trim().is_empty() {
            let slug = next_unique_slug("preamble");
            let tokens = estimate_tokens(&preamble_slice);
            sections.push(LineageSectionSummary {
                section_slug: slug,
                heading_level: 0,
                title: "Preamble".to_owned(),
                heading_path: vec!["Preamble".to_owned()],
                start_line: 1,
                end_line: first_heading_line as u32,
                subtree_end_line: first_heading_line as u32,
                estimated_tokens: tokens,
                subtree_estimated_tokens: tokens,
                content_sha256: section_sha256(&preamble_slice),
            });
        }
    }

    let mut breadcrumb_stack: Vec<(u8, String)> = Vec::new();
    for (pos, (line_idx, level, title)) in raw_headings.iter().enumerate() {
        while let Some((prev_level, _)) = breadcrumb_stack.last() {
            if *prev_level >= *level {
                breadcrumb_stack.pop();
            } else {
                break;
            }
        }
        breadcrumb_stack.push((*level, title.clone()));
        let heading_path: Vec<String> = breadcrumb_stack.iter().map(|(_, t)| t.clone()).collect();

        let next_any_line = raw_headings
            .get(pos + 1)
            .map(|h| h.0)
            .unwrap_or(total_lines);
        let subtree_end = raw_headings[pos + 1..]
            .iter()
            .find(|h| h.1 <= *level)
            .map(|h| h.0)
            .unwrap_or(total_lines);

        let own_slice = lines[*line_idx..next_any_line].join("\n");
        let subtree_slice = lines[*line_idx..subtree_end].join("\n");
        let base_slug = slugify_heading(title);
        let section_slug = next_unique_slug(&base_slug);

        sections.push(LineageSectionSummary {
            section_slug,
            heading_level: *level,
            title: title.clone(),
            heading_path,
            start_line: (*line_idx + 1) as u32,
            end_line: next_any_line as u32,
            subtree_end_line: subtree_end as u32,
            estimated_tokens: estimate_tokens(&own_slice),
            subtree_estimated_tokens: estimate_tokens(&subtree_slice),
            content_sha256: section_sha256(&own_slice),
        });
    }

    sections
}

/// Extracts the exact Markdown slice for a parsed section.
pub fn slice_section(
    markdown: &str,
    section: &LineageSectionSummary,
    include_children: bool,
) -> String {
    let lines = split_lines(markdown);
    if lines.is_empty() {
        return String::new();
    }
    let start = section.start_line.saturating_sub(1) as usize;
    let end = if include_children {
        section.subtree_end_line as usize
    } else {
        section.end_line as usize
    }
    .min(lines.len());
    if start >= end {
        return String::new();
    }
    lines[start..end].join("\n")
}

/// Replaces the target section's line range with `new_section_markdown`.
pub fn splice_section(
    markdown: &str,
    section: &LineageSectionSummary,
    include_children: bool,
    new_section_markdown: &str,
) -> String {
    let lines = split_lines(markdown);
    let start = section.start_line.saturating_sub(1) as usize;
    let end = if include_children {
        section.subtree_end_line as usize
    } else {
        section.end_line as usize
    }
    .min(lines.len());
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 16);
    for l in lines.iter().take(start) {
        out.push((*l).to_owned());
    }
    for l in split_lines(new_section_markdown.trim_end_matches('\n')) {
        out.push(l.to_owned());
    }
    for l in lines.iter().skip(end) {
        out.push((*l).to_owned());
    }
    out.join("\n")
}

/// Builds a concise line-by-line unified diff snippet between two text slices.
pub fn build_unified_diff(from_text: &str, to_text: &str) -> String {
    let old_lines = split_lines(from_text);
    let new_lines = split_lines(to_text);
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < old_lines.len().saturating_sub(prefix)
        && suffix < new_lines.len().saturating_sub(prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_end = old_lines.len() - suffix;
    let new_end = new_lines.len() - suffix;
    if prefix == old_end && prefix == new_end {
        return String::new();
    }

    let mut out = String::new();
    let context_start = prefix.saturating_sub(1);
    for line in &old_lines[context_start..prefix] {
        out.push(' ');
        out.push_str(line);
        out.push('\n');
    }
    for line in &old_lines[prefix..old_end] {
        out.push('-');
        out.push_str(line);
        out.push('\n');
    }
    for line in &new_lines[prefix..new_end] {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    let context_end = (old_end + 1).min(old_lines.len());
    for line in &old_lines[old_end..context_end] {
        out.push(' ');
        out.push_str(line);
        out.push('\n');
    }
    out.trim_end_matches('\n').to_owned()
}

/// Computes a structured section-level diff between two revisions of the same document.
pub fn diff_markdown_revisions(
    doc_id: Uuid,
    slug: &str,
    from_revision: i64,
    from_markdown: &str,
    to_revision: i64,
    to_markdown: &str,
) -> LineageRevisionDiff {
    let from_sections = parse_markdown_sections(from_markdown);
    let to_sections = parse_markdown_sections(to_markdown);
    let from_map: HashMap<&str, &LineageSectionSummary> = from_sections
        .iter()
        .map(|s| (s.section_slug.as_str(), s))
        .collect();
    let to_map: HashMap<&str, &LineageSectionSummary> = to_sections
        .iter()
        .map(|s| (s.section_slug.as_str(), s))
        .collect();

    let mut added_sections = Vec::new();
    let mut removed_sections = Vec::new();
    let mut modified_sections = Vec::new();
    let mut seen = HashSet::new();

    for sec in &to_sections {
        seen.insert(sec.section_slug.as_str());
        if let Some(prev) = from_map.get(sec.section_slug.as_str()) {
            if prev.content_sha256 != sec.content_sha256 {
                let old_slice = slice_section(from_markdown, prev, false);
                let new_slice = slice_section(to_markdown, sec, false);
                modified_sections.push(LineageSectionDiffEntry {
                    section_slug: sec.section_slug.clone(),
                    title: sec.title.clone(),
                    heading_level: sec.heading_level,
                    unified_diff: build_unified_diff(&old_slice, &new_slice),
                });
            }
        } else {
            added_sections.push(sec.clone());
        }
    }

    for sec in &from_sections {
        if !seen.contains(sec.section_slug.as_str())
            && !to_map.contains_key(sec.section_slug.as_str())
        {
            removed_sections.push(sec.clone());
        }
    }

    let has_changes =
        !added_sections.is_empty() || !removed_sections.is_empty() || !modified_sections.is_empty();

    LineageRevisionDiff {
        doc_id,
        slug: slug.to_owned(),
        from_revision,
        to_revision,
        added_sections,
        removed_sections,
        modified_sections,
        has_changes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_fenced_code_block_hashes_and_disambiguates_duplicate_headings() {
        let md = "Intro line.\n\n# Overview\nBody.\n```bash\n# not a heading\necho hi\n```\n## Details\nA.\n## Details\nB.\n";
        let sections = parse_markdown_sections(md);
        let slugs: Vec<&str> = sections.iter().map(|s| s.section_slug.as_str()).collect();
        assert_eq!(slugs, vec!["preamble", "overview", "details", "details-2"]);
        let overview = slice_section(md, &sections[1], false);
        assert!(overview.contains("# not a heading"));
    }

    #[test]
    fn splices_and_diffs_only_target_section() {
        let md = "# A\nold a\n# B\nkeep b\n";
        let sections = parse_markdown_sections(md);
        let patched = splice_section(md, &sections[0], false, "# A\nnew a");
        assert!(patched.contains("new a"));
        assert!(patched.contains("keep b"));
        let diff = diff_markdown_revisions(Uuid::nil(), "spec", 1, md, 2, &patched);
        assert_eq!(diff.modified_sections.len(), 1);
        assert_eq!(diff.modified_sections[0].section_slug, "a");
        assert!(diff.modified_sections[0].unified_diff.contains("-old a"));
        assert!(diff.modified_sections[0].unified_diff.contains("+new a"));
    }
}
