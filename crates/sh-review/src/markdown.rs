//! The review as pull-request Markdown (migration-review plan U6, KTD12).
//!
//! - Layout: a title, the header (base and head, R3), the warnings in
//!   [`Review::notices`] order, the counts, then one section per changed
//!   table in change-list order. With no changes, "No schema changes"
//!   replaces the counts and sections (R19).
//! - Literal by construction (R21): headings, lists and paragraphs only,
//!   never tables; every value from the schema, git or the filesystem is a
//!   [`code_span`]. The per-table lines are `sh-model`'s summary lines, each
//!   written as one code span, so the wording matches the diff preview.
//! - Deterministic (R20): LF only, one trailing newline, no timestamps and
//!   no local paths; the same review gives the same bytes.
//! - Within GitHub's comment limit (R22): at most [`MARKDOWN_BUDGET`] UTF-16
//!   code units. Sections are dropped whole from the end and a last line
//!   says how many; the header, warnings and counts are always kept.

use std::fmt::Write as _;

use crate::escape::code_span;
use crate::model::{ChangeEntry, NO_SCHEMA_CHANGES, Notice, Review, Segment, count};

/// The most UTF-16 code units the Markdown takes: GitHub allows 65,536 per
/// comment; the rest is a margin for how it counts.
pub const MARKDOWN_BUDGET: usize = 65_000;
const _: () = assert!(MARKDOWN_BUDGET < 65_536);

/// The review as Markdown for a pull request.
pub fn markdown(review: &Review) -> String {
    markdown_within(review, MARKDOWN_BUDGET)
}

fn markdown_within(review: &Review, budget: usize) -> String {
    let header = review.header();
    let mut out = String::from("## Schema review\n\n");
    let _ = writeln!(out, "- **Base:** {}", inline(&header.base_segments()));
    let _ = writeln!(out, "- **Head:** {}", inline(&header.head_segments()));
    for n in review.notices() {
        let _ = write!(out, "\n**Warning:** {}\n", inline(&n.segments()));
    }

    if review.is_empty() {
        let _ = writeln!(out, "\n{NO_SCHEMA_CHANGES}");
        let differ = review
            .notices()
            .iter()
            .find(|n| matches!(n, Notice::NotCompared { differ: true, .. }));
        if let Some(n) = differ {
            let _ = write!(out, "\n{}\n", inline(&n.segments()));
        }
        return out;
    }

    out.push_str("\n**Summary**\n\n");
    for line in review.count_lines() {
        let _ = writeln!(out, "- {line}");
    }

    let entries = review.entries();
    let mut used = utf16_len(&out);
    let reserve = utf16_len(&trailer(entries.len()));
    for (i, entry) in entries.iter().enumerate() {
        let s = section(entry);
        let last = i + 1 == entries.len();
        let need = utf16_len(&s) + if last { 0 } else { reserve };
        if used + need > budget {
            out.push_str(&trailer(entries.len() - i));
            return out;
        }
        used += utf16_len(&s);
        out.push_str(&s);
    }
    out
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn trailer(omitted: usize) -> String {
    format!(
        "\n... and {} not shown\n",
        count(omitted, "more table", "more tables")
    )
}

/// Segments with every value as a code span.
fn inline(segments: &[Segment]) -> String {
    segments
        .iter()
        .map(|s| match s {
            Segment::Text(t) => t.clone(),
            Segment::Value(v) => code_span(v),
        })
        .collect()
}

/// One table's section: its heading, then each summary line as a code
/// span.
fn section(entry: &ChangeEntry) -> String {
    let mut s = format!("\n### {}\n\n", inline(&entry.heading()));
    for line in &entry.lines {
        let _ = writeln!(s, "- {}", code_span(line));
    }
    s
}
