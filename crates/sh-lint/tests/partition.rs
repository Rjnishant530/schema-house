//! Settings partition (R13, R17), the added/resolved comparison (R18,
//! KTD12) and the Markdown report (R20).

mod common;

use common::*;
use sh_lint::{Rule, StaleSuppression, check, compare, partition, report_markdown};
use sh_model::{
    AcceptedChanges, DiagramDoc, Dialect, SchemaModel, Suppression, SuppressionKey, TableLayout,
};

/// `orders` (no PK, unindexed FK) and `users`, a pair that fires two
/// rules on `orders` and one on `users`.
fn schema() -> SchemaModel {
    let orders = with_fk(
        table("orders", &["user_id"]),
        &["user_id"],
        "users",
        &["id"],
    );
    model(vec![orders, table("users", &["id"])])
}

fn doc() -> DiagramDoc {
    let mut doc = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    doc.tables
        .insert(qn("public", "orders"), TableLayout::at(0, 0));
    doc.tables
        .insert(qn("public", "users"), TableLayout::at(0, 0));
    doc
}

fn suppress(doc: &mut DiagramDoc, table: &str, key: SuppressionKey, reason: &str) {
    doc.tables
        .get_mut(&qn("public", table))
        .unwrap()
        .suppress
        .insert(
            key,
            Suppression {
                reason: reason.into(),
            },
        );
}

#[test]
fn without_settings_every_finding_is_open() {
    let findings = check(&schema(), Dialect::PostgreSql);
    assert_eq!(findings.len(), 3);
    let p = partition(&findings, &doc());
    assert_eq!(p.open, findings);
    assert!(p.suppressed.is_empty() && p.stale.is_empty());
}

#[test]
fn switched_off_rule_yields_no_findings() {
    let findings = check(&schema(), Dialect::PostgreSql);
    let mut doc = doc();
    doc.lint.disabled_rules.insert("no-primary-key".into());
    suppress(
        &mut doc,
        "users",
        SuppressionKey::table("no-primary-key"),
        "",
    );
    let p = partition(&findings, &doc);
    assert!(p.open.iter().all(|f| f.rule != Rule::NoPrimaryKey));
    assert_eq!(p.open.len(), 1);
    assert!(p.suppressed.is_empty());
    assert!(
        p.stale.is_empty(),
        "a switched-off rule's suppression is not stale"
    );
}

#[test]
fn matching_suppression_moves_its_finding_with_the_reason() {
    let findings = check(&schema(), Dialect::PostgreSql);
    let mut doc = doc();
    suppress(
        &mut doc,
        "orders",
        SuppressionKey::columns("fk-without-index", ["user_id"]),
        "Tiny table.",
    );
    let p = partition(&findings, &doc);
    assert_eq!(p.suppressed.len(), 1);
    assert_eq!(p.suppressed[0].finding.rule, Rule::FkWithoutIndex);
    assert_eq!(p.suppressed[0].reason, "Tiny table.");
    assert_eq!(p.open.len(), 2);
    assert!(p.stale.is_empty());
}

#[test]
fn unmatched_suppression_is_stale_and_unknown_rules_are_ignored() {
    let findings = check(&schema(), Dialect::PostgreSql);
    let mut doc = doc();
    let stale_key = SuppressionKey::index("redundant-index", "gone_idx");
    suppress(&mut doc, "orders", stale_key.clone(), "old");
    suppress(&mut doc, "orders", SuppressionKey::table("future-rule"), "");
    doc.lint.disabled_rules.insert("future-rule".into());
    let p = partition(&findings, &doc);
    assert_eq!(p.open.len(), 3);
    assert_eq!(
        p.stale,
        [StaleSuppression {
            table: qn("public", "orders"),
            key: stale_key,
            reason: "old".into(),
        }]
    );
}

#[test]
fn compare_maps_accepted_renames_before_comparing() {
    let old = check(&schema(), Dialect::PostgreSql);
    let mut renamed = schema();
    let mut t = renamed.tables.remove(&qn("public", "orders")).unwrap();
    t.name = qn("public", "purchases");
    renamed.insert_table(t);
    let new = check(&renamed, Dialect::PostgreSql);
    let accepted =
        AcceptedChanges::none().with_rename(qn("public", "orders"), qn("public", "purchases"));
    let cmp = compare(&old, &new, &accepted);
    assert!(cmp.added.is_empty(), "{:?}", cmp.added);
    assert!(cmp.resolved.is_empty(), "{:?}", cmp.resolved);

    // Without the accepted rename the same change is added plus resolved.
    let cmp = compare(&old, &new, &AcceptedChanges::none());
    assert_eq!((cmp.added.len(), cmp.resolved.len()), (2, 2));
}

#[test]
fn compare_lists_a_new_unindexed_fk_as_added_and_a_dropped_index_as_resolved() {
    let base = with_index(
        with_pk(
            with_fk(
                table("orders", &["id", "user_id"]),
                &["user_id"],
                "users",
                &["id"],
            ),
            &["id"],
        ),
        index("orders_user_idx", &["user_id"]),
    );
    let mut redundant = base.clone();
    redundant.indexes.push(index("orders_id_idx", &["id"]));
    let users = with_pk(table("users", &["id"]), &["id"]);
    let old = check(&model(vec![redundant, users.clone()]), Dialect::PostgreSql);

    let mut unindexed = base;
    unindexed.indexes.clear();
    let new = check(&model(vec![unindexed, users]), Dialect::PostgreSql);

    let cmp = compare(&old, &new, &AcceptedChanges::none());
    let added: Vec<_> = cmp.added.iter().map(|f| f.rule).collect();
    let resolved: Vec<_> = cmp.resolved.iter().map(|f| f.rule).collect();
    assert_eq!(added, [Rule::FkWithoutIndex]);
    assert_eq!(resolved, [Rule::RedundantIndex]);
}

fn report_schema() -> SchemaModel {
    let mut accounts = with_pk(
        table("accounts", &["tenant_id", "id", "note"]),
        &["tenant_id", "id"],
    );
    accounts.indexes.push(index("idx_tenant", &["tenant_id"]));
    let orders = with_fk(
        typed("orders", &[("customer_id", "integer"), ("note", "text")]),
        &["customer_id"],
        "customers",
        &["id"],
    );
    let customers = with_pk(typed("customers", &[("id", "bigint")]), &["id"]);
    let mut odd = table("odd`name", &["x"]);
    odd.name = qn("public", "odd`name");
    model(vec![accounts, orders, customers, odd])
}

#[test]
fn report_matches_golden_and_ignores_input_order() {
    let findings = check(&report_schema(), Dialect::PostgreSql);
    let report = report_markdown(&findings, Dialect::PostgreSql);
    assert_golden("report.md", &report);
    let mut shuffled = findings.clone();
    shuffled.reverse();
    shuffled.rotate_left(2);
    assert_eq!(report_markdown(&shuffled, Dialect::PostgreSql), report);
}

#[test]
fn empty_report_says_so() {
    assert_eq!(
        report_markdown(&[], Dialect::Sqlite),
        "## Schema checks (SQLite)\n\nNo open findings.\n"
    );
}
