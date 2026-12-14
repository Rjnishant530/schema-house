//! Schema lint: deterministic built-in checks over a [`SchemaModel`]
//! (schema-lint plan R1-R6, KTD3).
//!
//! - [`check`] computes raw findings from the schema and dialect alone, so
//!   every teammate sees the same findings for the same snapshot (R6).
//! - [`partition`] applies the document's rule switches and suppressions
//!   (R13-R17). It is cheap, so the app reruns it on every document edit
//!   while caching [`check`] per schema (KTD2).
//! - [`compare`] lists what a schema change adds and resolves (R18, KTD12).
//! - [`report_markdown`] renders open findings for a pull request (R20).
//!
//! No egui, no I/O, and no SQL text: fix SQL lives in `sh-export` (KTD10).

mod finding;
mod normalize;
mod report;
mod rules;

use std::collections::{BTreeMap, BTreeSet};

use sh_model::{AcceptedChanges, DiagramDoc, Dialect, QualifiedName, SchemaModel, SuppressionKey};

pub use finding::{Finding, FindingId, FixHint, Rule, Severity, Subject};
pub use report::report_markdown;

/// Every finding of every rule that applies to `dialect`, in the stable
/// order: table, rule id, object (then message).
pub fn check(schema: &SchemaModel, dialect: Dialect) -> Vec<Finding> {
    let mut findings = Vec::new();
    rules::run(schema, dialect, &mut findings);
    finding::sort(&mut findings);
    findings
}

/// A finding hidden by a suppression, with the suppression's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suppressed {
    pub finding: Finding,
    pub reason: String,
}

/// A suppression of an enabled, known rule that matches no finding: the
/// problem was fixed, or the object is spelled differently now. Listed so
/// it can be removed by hand (Assumptions).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleSuppression {
    pub table: QualifiedName,
    pub key: SuppressionKey,
    pub reason: String,
}

/// Findings split by the document's lint settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Partition {
    pub open: Vec<Finding>,
    pub suppressed: Vec<Suppressed>,
    pub stale: Vec<StaleSuppression>,
}

/// Splits `findings` into open and suppressed ones and lists stale
/// suppressions. Findings of switched-off rules are dropped. Suppressions
/// naming a rule this build does not know, or a switched-off rule, are
/// ignored (KTD4). Input order is kept.
pub fn partition(findings: &[Finding], doc: &DiagramDoc) -> Partition {
    let mut out = Partition::default();
    let mut matched: BTreeSet<FindingId> = BTreeSet::new();
    for finding in findings {
        if !doc.rule_enabled(finding.rule.id()) {
            continue;
        }
        let key = finding.key();
        let suppression = doc
            .tables
            .get(&finding.table)
            .and_then(|layout| layout.suppress.get(&key));
        match suppression {
            Some(s) => {
                matched.insert(FindingId {
                    table: finding.table.clone(),
                    key,
                });
                out.suppressed.push(Suppressed {
                    finding: finding.clone(),
                    reason: s.reason.clone(),
                });
            }
            None => out.open.push(finding.clone()),
        }
    }
    for (table, layout) in &doc.tables {
        for (key, s) in &layout.suppress {
            let live = Rule::from_id(&key.rule).is_some() && doc.rule_enabled(&key.rule);
            let id = FindingId {
                table: table.clone(),
                key: key.clone(),
            };
            if live && !matched.contains(&id) {
                out.stale.push(StaleSuppression {
                    table: id.table,
                    key: id.key,
                    reason: s.reason.clone(),
                });
            }
        }
    }
    out
}

/// What a schema change does to the findings (R18).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comparison {
    /// Findings of the new schema whose identity the old one lacked.
    pub added: Vec<Finding>,
    /// Findings of the old schema whose identity the new one lacks, as
    /// they were (old table names).
    pub resolved: Vec<Finding>,
}

/// Compares two finding lists by identity (KTD6). Old findings on a table
/// renamed by `accepted` are compared under the new name first, so a
/// rename alone adds and resolves nothing (KTD12). Filter both sides with
/// [`partition`] first to compare open findings only.
pub fn compare(old: &[Finding], new: &[Finding], accepted: &AcceptedChanges) -> Comparison {
    let renames: BTreeMap<&QualifiedName, &QualifiedName> = accepted
        .renames
        .iter()
        .map(|(from, to)| (from, to))
        .collect();
    let renamed = |f: &Finding| {
        let mut id = f.id();
        if let Some(to) = renames.get(&f.table) {
            id.table = (*to).clone();
        }
        id
    };
    let old_ids: BTreeSet<FindingId> = old.iter().map(renamed).collect();
    let new_ids: BTreeSet<FindingId> = new.iter().map(Finding::id).collect();
    let mut cmp = Comparison {
        added: new
            .iter()
            .filter(|f| !old_ids.contains(&f.id()))
            .cloned()
            .collect(),
        resolved: old
            .iter()
            .filter(|f| !new_ids.contains(&renamed(f)))
            .cloned()
            .collect(),
    };
    finding::sort(&mut cmp.added);
    finding::sort(&mut cmp.resolved);
    cmp
}
