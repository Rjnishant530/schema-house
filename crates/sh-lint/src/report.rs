//! The Markdown report for a pull request (R20).

use std::fmt::Write as _;

use sh_model::Dialect;

use crate::finding::{self, Finding, Rule, Severity};

/// Every finding in `open` as Markdown, grouped by rule in [`Rule::ALL`]
/// order and sorted within each group, so the text does not depend on the
/// input order.
pub fn report_markdown(open: &[Finding], dialect: Dialect) -> String {
    let mut sorted = open.to_vec();
    finding::sort(&mut sorted);
    let mut out = format!("## Schema checks ({})\n\n", dialect.display_name());
    if sorted.is_empty() {
        out.push_str("No open findings.\n");
        return out;
    }
    let warnings = sorted
        .iter()
        .filter(|f| f.severity() == Severity::Warning)
        .count();
    let infos = sorted.len() - warnings;
    let _ = writeln!(
        out,
        "{} open {}: {warnings} {}, {infos} info.",
        sorted.len(),
        plural(sorted.len(), "finding", "findings"),
        plural(warnings, "warning", "warnings"),
    );
    for rule in Rule::ALL {
        let group: Vec<&Finding> = sorted.iter().filter(|f| f.rule == rule).collect();
        if group.is_empty() {
            continue;
        }
        let _ = writeln!(
            out,
            "\n### {} (`{}`, {})\n",
            rule.title(),
            rule.id(),
            rule.severity().label()
        );
        for f in group {
            let _ = writeln!(
                out,
                "- {}: {}",
                code(&f.table.to_string()),
                escape(&f.message)
            );
        }
    }
    out
}

fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

/// A Markdown code span that survives backticks inside `text`.
fn code(text: &str) -> String {
    let text = one_line(text);
    let longest = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest + 1);
    if longest == 0 {
        format!("{fence}{text}{fence}")
    } else {
        format!("{fence} {text} {fence}")
    }
}

/// Plain text with the characters Markdown would interpret escaped.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in one_line(text).chars() {
        if matches!(c, '\\' | '`' | '*' | '[' | ']' | '<' | '>' | '|') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}
