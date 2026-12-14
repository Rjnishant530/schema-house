//! U3: schema diff and rename suggestions (R16, KTD8).

mod common;

use common::{model, qn, table};
use sh_model::{
    AcceptedChanges, CheckConstraint, Column, ForeignKey, Index, ItemChange, PrimaryKey,
    RenameSource, SchemaModel, Table, TableKind, UniqueConstraint, diff,
};

fn fk(name: &str, cols: &[&str], to: &str, ref_cols: &[&str]) -> ForeignKey {
    ForeignKey {
        name: Some(name.into()),
        columns: cols.iter().map(|c| c.to_string()).collect(),
        referenced_table: qn("public", to),
        referenced_columns: ref_cols.iter().map(|c| c.to_string()).collect(),
        on_delete: Default::default(),
        on_update: Default::default(),
    }
}

fn index(name: &str, cols: &[&str]) -> Index {
    Index {
        name: name.into(),
        columns: cols.iter().map(|c| c.to_string()).collect(),
        unique: false,
        method: None,
        predicate: None,
    }
}

fn cols(prefix: &str, n: usize) -> Vec<String> {
    (0..n).map(|i| format!("{prefix}{i}")).collect()
}

fn table_owned(name: &str, cols: &[String]) -> Table {
    let refs: Vec<&str> = cols.iter().map(String::as_str).collect();
    table(name, &refs)
}

fn base() -> SchemaModel {
    let users = table("users", &["id", "email", "name"]);
    let mut orders = table("orders", &["id", "user_id", "total"]);
    orders
        .foreign_keys
        .push(fk("orders_user_fk", &["user_id"], "users", &["id"]));
    let legacy = table("legacy_sessions", &["id", "user_id", "token"]);
    model(vec![users, orders, legacy])
}

#[test]
fn identical_models_have_no_changes() {
    let cs = diff(&base(), &base(), &[]);
    assert!(cs.is_empty());
    let summary = cs.summary(&AcceptedChanges::suggested(&cs));
    assert!(summary.lines.is_empty());
    assert_eq!(summary.counts, Default::default());
}

/// AE3: one removed table, one added table, one added index.
#[test]
fn ae3_drop_add_and_index() {
    let old = base();
    let mut new = base();
    new.tables.remove(&qn("public", "legacy_sessions"));
    let mut audit = table("audit_log", &["id", "user_id", "action", "at"]);
    audit
        .foreign_keys
        .push(fk("audit_user_fk", &["user_id"], "users", &["id"]));
    new.insert_table(audit);
    new.table_mut(&qn("public", "users"))
        .unwrap()
        .indexes
        .push(index("users_email_idx", &["email"]));

    let cs = diff(&old, &new, &[]);
    assert_eq!(cs.removed_tables, vec![qn("public", "legacy_sessions")]);
    assert_eq!(cs.added_tables, vec![qn("public", "audit_log")]);
    assert!(cs.rename_candidates.is_empty());
    assert_eq!(cs.changed_tables.len(), 1);
    let users = &cs.changed_tables[0];
    assert_eq!(users.table, qn("public", "users"));
    assert_eq!(
        users.indexes,
        vec![ItemChange::Added(index("users_email_idx", &["email"]))]
    );
    assert!(users.columns.is_empty());
    assert!(users.foreign_keys.is_empty());
    assert!(users.primary_key.is_none());

    let summary = cs.summary(&AcceptedChanges::suggested(&cs));
    assert_eq!(summary.counts.tables_added, 1);
    assert_eq!(summary.counts.tables_removed, 1);
    assert_eq!(summary.counts.tables_renamed, 0);
    assert_eq!(summary.counts.tables_changed, 1);
    assert_eq!(summary.counts.indexes_added, 1);
    assert_eq!(summary.counts.columns_added, 0);
    assert_eq!(
        summary.lines,
        vec![
            "Add table public.audit_log".to_string(),
            "Remove table public.legacy_sessions".to_string(),
            "public.users: add index users_email_idx (email)".to_string(),
        ]
    );
}

/// AE4: an explicit rename is proposed with source Explicit.
#[test]
fn ae4_explicit_rename_is_proposed() {
    let old = model(vec![table("users", &["id", "email"])]);
    // Very different columns, so only the explicit statement links them.
    let new = model(vec![table("accounts", &["id", "login", "x", "y", "z"])]);
    let cs = diff(
        &old,
        &new,
        &[(qn("public", "users"), qn("public", "accounts"))],
    );
    assert_eq!(cs.rename_candidates.len(), 1);
    let c = &cs.rename_candidates[0];
    assert_eq!(c.from, qn("public", "users"));
    assert_eq!(c.to, qn("public", "accounts"));
    assert_eq!(c.source, RenameSource::Explicit);
    assert_eq!(c.confidence, 100);
    assert!(c.alternatives.is_empty());
    // The renamed table's own column changes are carried along.
    assert_eq!(c.changes.table, qn("public", "accounts"));
    assert!(!c.changes.columns.is_empty());

    // Raw add/remove are still reported; the summary folds accepted renames.
    assert_eq!(cs.removed_tables, vec![qn("public", "users")]);
    assert_eq!(cs.added_tables, vec![qn("public", "accounts")]);
    let accepted = AcceptedChanges::suggested(&cs);
    let summary = cs.summary(&accepted);
    assert_eq!(summary.counts.tables_renamed, 1);
    assert_eq!(summary.counts.tables_added, 0);
    assert_eq!(summary.counts.tables_removed, 0);
    assert_eq!(
        summary.lines[0],
        "Rename table public.users → public.accounts (explicit)"
    );
    assert!(
        summary
            .lines
            .iter()
            .all(|l| !l.starts_with("Add table") && !l.starts_with("Remove table"))
    );

    // Unchecking the rename turns it back into a drop plus an add.
    let summary = cs.summary(&AcceptedChanges::none());
    assert_eq!(
        summary.lines,
        vec![
            "Add table public.accounts".to_string(),
            "Remove table public.users".to_string(),
        ]
    );
}

#[test]
fn explicit_rename_wins_over_heuristic_and_is_not_reused() {
    let c10 = cols("c", 10);
    let old = model(vec![
        table_owned("users", &c10),
        table_owned("people", &c10),
    ]);
    let new = model(vec![table_owned("accounts", &c10)]);
    let cs = diff(
        &old,
        &new,
        &[(qn("public", "users"), qn("public", "accounts"))],
    );
    assert_eq!(cs.rename_candidates.len(), 1);
    assert_eq!(cs.rename_candidates[0].source, RenameSource::Explicit);
    assert_eq!(cs.rename_candidates[0].from, qn("public", "users"));
}

#[test]
fn explicit_rename_counts_only_for_removed_to_added() {
    let old = base();
    let mut new = base();
    new.insert_table(table("foo", &["a"]));
    // `orders` still exists, so it was not renamed.
    let cs = diff(&old, &new, &[(qn("public", "orders"), qn("public", "foo"))]);
    assert!(cs.rename_candidates.is_empty());

    // `users` -> `orders`: target is not newly added.
    let mut new = base();
    new.tables.remove(&qn("public", "users"));
    let cs = diff(
        &old,
        &new,
        &[(qn("public", "users"), qn("public", "orders"))],
    );
    assert!(cs.rename_candidates.is_empty());
}

#[test]
fn explicit_rename_chains_collapse() {
    let old = model(vec![table("a", &["id"])]);
    let new = model(vec![table("c", &["zzz"])]);
    let cs = diff(
        &old,
        &new,
        &[
            (qn("public", "a"), qn("public", "b")),
            (qn("public", "b"), qn("public", "c")),
        ],
    );
    assert_eq!(cs.rename_candidates.len(), 1);
    assert_eq!(cs.rename_candidates[0].from, qn("public", "a"));
    assert_eq!(cs.rename_candidates[0].to, qn("public", "c"));
    assert_eq!(cs.rename_candidates[0].source, RenameSource::Explicit);
}

fn heuristic_case(common: usize, old_n: usize, new_n: usize) -> sh_model::ChangeSet {
    let old_cols = cols("c", old_n);
    let mut new_cols = cols("c", common);
    new_cols.extend(cols("x", new_n - common));
    let old = model(vec![table_owned("customer", &old_cols)]);
    let new = model(vec![table_owned("customers", &new_cols)]);
    diff(&old, &new, &[])
}

#[test]
fn heuristic_rename_9_of_10_is_suggested() {
    let cs = heuristic_case(9, 10, 10);
    assert_eq!(cs.rename_candidates.len(), 1);
    let c = &cs.rename_candidates[0];
    assert_eq!(c.from, qn("public", "customer"));
    assert_eq!(c.to, qn("public", "customers"));
    assert_eq!(c.source, RenameSource::Heuristic);
    assert_eq!(c.confidence, 90);
    assert!(c.alternatives.is_empty());
    let summary = cs.summary(&AcceptedChanges::suggested(&cs));
    assert_eq!(
        summary.lines[0],
        "Rename table public.customer → public.customers (suggested: 90% of columns match)"
    );
    assert!(
        summary
            .lines
            .contains(&"public.customers: add column x0 text".to_string())
    );
    assert!(
        summary
            .lines
            .contains(&"public.customers: remove column c9".to_string())
    );
}

#[test]
fn heuristic_rename_5_of_10_is_not_suggested() {
    assert!(heuristic_case(5, 10, 10).rename_candidates.is_empty());
}

#[test]
fn heuristic_threshold_is_80_percent_of_the_larger_table() {
    assert_eq!(heuristic_case(8, 10, 10).rename_candidates.len(), 1);
    assert!(heuristic_case(7, 10, 10).rename_candidates.is_empty());
    // 10 common of max(10, 12) = 83%.
    assert_eq!(heuristic_case(10, 10, 12).rename_candidates.len(), 1);
    // 10 common of max(10, 13) = 76%.
    assert!(heuristic_case(10, 10, 13).rename_candidates.is_empty());
}

#[test]
fn heuristic_requires_same_table_kind() {
    let c = cols("c", 4);
    let old = model(vec![table_owned("t_old", &c)]);
    let mut view = table_owned("t_new", &c);
    view.kind = TableKind::View;
    let new = model(vec![view]);
    assert!(diff(&old, &new, &[]).rename_candidates.is_empty());
}

#[test]
fn two_dropped_two_added_gives_best_matches_with_alternatives() {
    let customer = ["id", "name", "email", "phone", "a", "b", "c", "d", "e", "f"];
    let client = ["id", "name", "email", "phone", "a", "b", "c", "d", "g", "h"];
    let old = model(vec![table("customer", &customer), table("client", &client)]);
    let new = model(vec![
        table("customers", &customer),
        table("clients", &client),
    ]);
    let cs = diff(&old, &new, &[]);
    assert_eq!(cs.rename_candidates.len(), 2, "{cs:#?}");

    let froms: Vec<_> = cs.rename_candidates.iter().map(|c| &c.from).collect();
    let tos: Vec<_> = cs.rename_candidates.iter().map(|c| &c.to).collect();
    assert_ne!(froms[0], froms[1]);
    assert_ne!(tos[0], tos[1]);

    // Sorted by `from`.
    let client_c = &cs.rename_candidates[0];
    assert_eq!(client_c.from, qn("public", "client"));
    assert_eq!(client_c.to, qn("public", "clients"));
    assert_eq!(client_c.confidence, 100);
    let customer_c = &cs.rename_candidates[1];
    assert_eq!(customer_c.from, qn("public", "customer"));
    assert_eq!(customer_c.to, qn("public", "customers"));

    for c in &cs.rename_candidates {
        assert_eq!(c.source, RenameSource::Heuristic);
        assert_eq!(c.alternatives.len(), 2, "{c:#?}");
        for alt in &c.alternatives {
            assert_eq!(alt.confidence, 80);
            // Each alternative shares exactly one side with the pick.
            assert!((alt.from == c.from) ^ (alt.to == c.to));
        }
    }
    // Deterministic.
    assert_eq!(cs, diff(&old, &new, &[]));
}

#[test]
fn column_rename_is_a_column_change() {
    let old = model(vec![table("users", &["id", "email", "name"])]);
    let new = model(vec![table("users", &["id", "email", "full_name"])]);
    let cs = diff(&old, &new, &[]);
    assert!(cs.added_tables.is_empty());
    assert!(cs.removed_tables.is_empty());
    assert!(cs.rename_candidates.is_empty());
    assert_eq!(cs.changed_tables.len(), 1);
    assert_eq!(
        cs.changed_tables[0].columns,
        vec![
            ItemChange::Removed(Column::new("name", "text")),
            ItemChange::Added(Column::new("full_name", "text")),
        ]
    );
    let summary = cs.summary(&AcceptedChanges::suggested(&cs));
    assert_eq!(summary.counts.columns_added, 1);
    assert_eq!(summary.counts.columns_removed, 1);
}

#[test]
fn column_alterations_are_reported() {
    let mut old_t = table("t", &["id", "n"]);
    old_t.columns[1].data_type = "integer".into();
    let mut new_t = old_t.clone();
    new_t.columns[1].data_type = "bigint".into();
    new_t.columns[1].nullable = false;
    new_t.columns[1].default = Some("0".into());
    let cs = diff(
        &model(vec![old_t.clone()]),
        &model(vec![new_t.clone()]),
        &[],
    );
    assert_eq!(
        cs.changed_tables[0].columns,
        vec![ItemChange::Altered {
            old: old_t.columns[1].clone(),
            new: new_t.columns[1].clone(),
        }]
    );
    let summary = cs.summary(&AcceptedChanges::none());
    assert_eq!(
        summary.lines,
        vec![
            "public.t: alter column n: type integer → bigint, nullable → NOT NULL, default changed"
                .to_string()
        ]
    );
    assert_eq!(summary.counts.columns_altered, 1);
}

#[test]
fn column_reorder_alone_is_not_a_change() {
    let old = model(vec![table("t", &["a", "b"])]);
    let new = model(vec![table("t", &["b", "a"])]);
    assert!(diff(&old, &new, &[]).is_empty());
}

#[test]
fn constraint_and_fk_changes_are_reported() {
    let mut old_t = table("t", &["id", "a", "b"]);
    old_t.primary_key = Some(PrimaryKey {
        name: Some("t_pkey".into()),
        columns: vec!["id".into()],
    });
    old_t.unique_constraints.push(UniqueConstraint {
        name: Some("t_a_key".into()),
        columns: vec!["a".into()],
    });
    old_t.check_constraints.push(CheckConstraint {
        name: Some("t_b_check".into()),
        expression: "b > 0".into(),
    });
    // An unnamed FK (SQLite style) that changes target column.
    old_t.foreign_keys.push(ForeignKey {
        name: None,
        columns: vec!["a".into()],
        referenced_table: qn("public", "t"),
        referenced_columns: vec!["id".into()],
        on_delete: Default::default(),
        on_update: Default::default(),
    });

    let mut new_t = old_t.clone();
    new_t.primary_key.as_mut().unwrap().columns.push("a".into());
    new_t.unique_constraints.clear();
    new_t.check_constraints[0].expression = "b >= 0".into();
    new_t.foreign_keys[0].referenced_columns = vec!["a".into()];
    new_t.foreign_keys.push(fk("t_b_fk", &["b"], "t", &["id"]));

    let cs = diff(
        &model(vec![old_t.clone()]),
        &model(vec![new_t.clone()]),
        &[],
    );
    let ch = &cs.changed_tables[0];
    assert!(matches!(ch.primary_key, Some(ItemChange::Altered { .. })));
    assert_eq!(
        ch.unique_constraints,
        vec![ItemChange::Removed(old_t.unique_constraints[0].clone())]
    );
    assert_eq!(
        ch.check_constraints,
        vec![ItemChange::Altered {
            old: old_t.check_constraints[0].clone(),
            new: new_t.check_constraints[0].clone(),
        }]
    );
    // Named FK added; unnamed FK shows as removed + added.
    assert_eq!(ch.foreign_keys.len(), 3, "{:#?}", ch.foreign_keys);
    let summary = cs.summary(&AcceptedChanges::none());
    assert_eq!(summary.counts.foreign_keys_added, 2);
    assert_eq!(summary.counts.foreign_keys_removed, 1);
    assert_eq!(summary.counts.constraints_altered, 2);
    assert_eq!(summary.counts.constraints_removed, 1);
    assert!(
        summary
            .lines
            .contains(&"public.t: add foreign key t_b_fk (b) → public.t (id)".to_string()),
        "{:#?}",
        summary.lines
    );
    assert!(
        summary
            .lines
            .contains(&"public.t: alter primary key t_pkey (id) → t_pkey (id, a)".to_string()),
        "{:#?}",
        summary.lines
    );
}

#[test]
fn summary_is_deterministic_and_sorted() {
    let old = model(vec![table("b", &["x"]), table("a", &["y"])]);
    let new = model(vec![table("d", &["p"]), table("c", &["q"])]);
    let cs = diff(&old, &new, &[]);
    let s1 = cs.summary(&AcceptedChanges::suggested(&cs));
    let s2 = diff(&old, &new, &[]).summary(&AcceptedChanges::suggested(&cs));
    assert_eq!(s1, s2);
    assert_eq!(
        s1.lines,
        vec![
            "Add table public.c".to_string(),
            "Add table public.d".to_string(),
            "Remove table public.a".to_string(),
            "Remove table public.b".to_string(),
        ]
    );
}

// ----- per-table change lines (history plan U4) --------------------------------

#[test]
fn table_change_lines_match_the_summary_lines() {
    let old = base();
    let mut new = base();
    let users = new.table_mut(&qn("public", "users")).unwrap();
    users.columns.push(Column::new("nickname", "text"));
    users.columns[1].nullable = false;
    let mut old = old;
    old.table_mut(&qn("public", "users"))
        .unwrap()
        .indexes
        .push(index("users_email_idx", &["email"]));

    let change = sh_model::diff_table(
        &old.tables[&qn("public", "users")],
        &new.tables[&qn("public", "users")],
    );
    let lines = change.summary_lines();
    assert_eq!(lines.len(), 3, "{lines:?}");
    let cs = diff(&old, &new, &[]);
    let summary = cs.summary(&AcceptedChanges::none());
    assert_eq!(lines, summary.lines);
}

#[test]
fn empty_table_change_has_no_lines() {
    let t = table("users", &["id"]);
    assert!(sh_model::diff_table(&t, &t).summary_lines().is_empty());
}

#[test]
fn column_rename_line() {
    assert_eq!(
        sh_model::column_rename_line(&qn("public", "accounts"), "mail", "email"),
        "public.accounts: rename column mail → email"
    );
}
