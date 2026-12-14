//! The five rules (R1-R5) on hand-built schemas, including AE1-AE5.

mod common;

use common::*;
use sh_lint::{Finding, FixHint, Rule, Severity, Subject, check};
use sh_model::{Dialect, EnumType, Index, SchemaModel, SuppressionObject, UnrepresentedObject};

fn of(findings: &[Finding], rule: Rule) -> Vec<&Finding> {
    findings.iter().filter(|f| f.rule == rule).collect()
}

fn rule_findings(schema: &SchemaModel, dialect: Dialect, rule: Rule) -> Vec<Finding> {
    check(schema, dialect)
        .into_iter()
        .filter(|f| f.rule == rule)
        .collect()
}

fn index_names(findings: &[Finding]) -> Vec<String> {
    findings
        .iter()
        .map(|f| match &f.object {
            SuppressionObject::Index(n) => n.clone(),
            other => panic!("not an index finding: {other:?}"),
        })
        .collect()
}

// ---------------------------------------------------------------- R1

#[test]
fn no_primary_key_reports_base_tables_only() {
    let schema = model(vec![
        table("audit_events", &["id"]),
        with_pk(table("users", &["id"]), &["id"]),
        view("active_users"),
    ]);
    let found = rule_findings(&schema, Dialect::PostgreSql, Rule::NoPrimaryKey);
    assert_eq!(found.len(), 1);
    let f = &found[0];
    assert_eq!(f.table, qn("public", "audit_events"));
    assert_eq!(f.object, SuppressionObject::Table);
    assert_eq!(f.severity(), Severity::Warning);
    assert_eq!(f.fix, None);
}

#[test]
fn no_primary_key_does_not_run_on_clickhouse() {
    let schema = model(vec![table("events", &["id"])]);
    assert!(rule_findings(&schema, Dialect::ClickHouse, Rule::NoPrimaryKey).is_empty());
}

// ---------------------------------------------------------------- R2

fn line_items(ix: Index) -> SchemaModel {
    let t = with_fk(
        table("line_items", &["order_id", "product_id", "created_at"]),
        &["order_id", "product_id"],
        "orders",
        &["id", "product_id"],
    );
    model(vec![with_index(t, ix)])
}

#[test]
fn ae1_fk_covered_by_leading_index_columns_in_any_order() {
    let covered = line_items(index(
        "li_idx",
        &["product_id", "order_id", "created_at DESC"],
    ));
    assert!(rule_findings(&covered, Dialect::PostgreSql, Rule::FkWithoutIndex).is_empty());

    let trailing = line_items(index("li_idx", &["created_at", "order_id", "product_id"]));
    let found = rule_findings(&trailing, Dialect::PostgreSql, Rule::FkWithoutIndex);
    assert_eq!(found.len(), 1);
    let f = &found[0];
    assert_eq!(
        f.object,
        SuppressionObject::Columns(strings(&["order_id", "product_id"]))
    );
    assert_eq!(
        f.fix,
        Some(FixHint::CreateIndex {
            columns: strings(&["order_id", "product_id"])
        })
    );
    assert_eq!(
        f.subject,
        Some(Subject::ForeignKey {
            columns: strings(&["order_id", "product_id"]),
            referenced_table: qn("public", "orders"),
        })
    );

    let mut partial = index("li_idx", &["order_id", "product_id"]);
    partial.predicate = Some("deleted_at IS NULL".into());
    let found = rule_findings(
        &line_items(partial),
        Dialect::PostgreSql,
        Rule::FkWithoutIndex,
    );
    assert_eq!(found.len(), 1);
}

#[test]
fn fk_covered_by_primary_key_or_unique_constraint() {
    let by_pk = with_pk(
        with_fk(
            table("items", &["order_id", "line"]),
            &["order_id"],
            "orders",
            &["id"],
        ),
        &["order_id", "line"],
    );
    let by_unique = with_unique(
        with_fk(
            table("profiles", &["user_id"]),
            &["user_id"],
            "users",
            &["id"],
        ),
        &["user_id"],
    );
    let trailing_pk = with_pk(
        with_fk(
            table("tags", &["book_id", "tag"]),
            &["tag"],
            "tag_names",
            &["name"],
        ),
        &["book_id", "tag"],
    );
    let schema = model(vec![by_pk, by_unique, trailing_pk]);
    let found = rule_findings(&schema, Dialect::PostgreSql, Rule::FkWithoutIndex);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].table, qn("public", "tags"));
}

#[test]
fn expression_index_entries_never_cover_a_foreign_key() {
    let t = with_index(
        with_fk(
            table("orders", &["customer_id"]),
            &["customer_id"],
            "customers",
            &["id"],
        ),
        index("orders_lower", &["lower(customer_id)"]),
    );
    let found = rule_findings(&model(vec![t]), Dialect::PostgreSql, Rule::FkWithoutIndex);
    assert_eq!(found.len(), 1);
}

#[test]
fn quoted_entry_with_direction_and_nulls_covers_its_column() {
    let t = with_index(
        with_fk(table("orders", &["Order_Id"]), &["Order_Id"], "o", &["id"]),
        index("ix", &["\"Order_Id\" DESC NULLS LAST"]),
    );
    assert!(rule_findings(&model(vec![t]), Dialect::PostgreSql, Rule::FkWithoutIndex).is_empty());
}

#[test]
fn ae2_mysql_and_mariadb_never_report_unindexed_foreign_keys() {
    let t = with_fk(
        table("orders", &["user_id"]),
        &["user_id"],
        "users",
        &["id"],
    );
    let schema = model(vec![t]);
    for d in [Dialect::MySql, Dialect::MariaDb] {
        assert!(
            rule_findings(&schema, d, Rule::FkWithoutIndex).is_empty(),
            "{d}"
        );
    }
    for d in [Dialect::CockroachDb, Dialect::PostgreSql, Dialect::Sqlite] {
        assert_eq!(
            rule_findings(&schema, d, Rule::FkWithoutIndex).len(),
            1,
            "{d}"
        );
    }
}

#[test]
fn two_foreign_keys_on_the_same_columns_share_one_finding() {
    let t = with_fk(
        with_fk(table("orders", &["ref"]), &["ref"], "a", &["id"]),
        &["ref"],
        "b",
        &["id"],
    );
    let found = rule_findings(&model(vec![t]), Dialect::PostgreSql, Rule::FkWithoutIndex);
    assert_eq!(found.len(), 1);
}

// ---------------------------------------------------------------- R3

/// `child.<col> <from>` references `parent.<col> <to>`, with an index so
/// only R3 can fire.
fn typed_fk(from: &str, to: &str) -> SchemaModel {
    let parent = with_pk(typed("parent", &[("ref", to)]), &["ref"]);
    let child = with_index(
        with_fk(
            typed("child", &[("ref", from)]),
            &["ref"],
            "parent",
            &["ref"],
        ),
        index("child_ref", &["ref"]),
    );
    model(vec![parent, child])
}

fn mismatches(from: &str, to: &str, dialect: Dialect) -> Vec<Finding> {
    rule_findings(&typed_fk(from, to), dialect, Rule::FkTypeMismatch)
}

#[test]
fn ae3_length_difference_reports_and_names_both_types() {
    let found = mismatches(
        "character varying(64)",
        "character varying(255)",
        Dialect::PostgreSql,
    );
    assert_eq!(found.len(), 1);
    let f = &found[0];
    assert!(f.message.contains("character varying(64)"), "{}", f.message);
    assert!(
        f.message.contains("character varying(255)"),
        "{}",
        f.message
    );
    assert_eq!(f.object, SuppressionObject::Columns(strings(&["ref"])));
    assert_eq!(f.severity(), Severity::Warning);
    assert!(mismatches("INTEGER", "integer", Dialect::PostgreSql).is_empty());
}

#[test]
fn equal_spellings_per_dialect_report_nothing() {
    for (from, to, d) in [
        ("int4", "integer", Dialect::PostgreSql),
        ("integer", "serial", Dialect::PostgreSql),
        ("bigint", "BIGSERIAL", Dialect::PostgreSql),
        ("varchar(10)", "character varying(10)", Dialect::PostgreSql),
        ("numeric(10, 2)", "decimal(10,2)", Dialect::PostgreSql),
        (
            "timestamptz",
            "timestamp with time zone",
            Dialect::PostgreSql,
        ),
        ("int(11)", "int", Dialect::MySql),
        ("integer", "int", Dialect::MySql),
        ("INT", "INTEGER", Dialect::Sqlite),
        ("INT", "INT8", Dialect::CockroachDb),
        ("STRING", "text", Dialect::CockroachDb),
        ("nvarchar(255)", "NVARCHAR(255)", Dialect::SqlServer),
        ("NUMBER(19)", "number( 19 )", Dialect::Oracle),
    ] {
        assert!(mismatches(from, to, d).is_empty(), "{from} -> {to} on {d}");
    }
}

#[test]
fn different_types_report() {
    for (from, to, d) in [
        ("bigint", "integer", Dialect::PostgreSql),
        ("timestamp", "timestamptz", Dialect::PostgreSql),
        ("VARCHAR(64)", "VARCHAR(255)", Dialect::Sqlite),
        ("INT4", "INT", Dialect::CockroachDb),
        ("int unsigned", "int", Dialect::MySql),
        ("TEXT", "INTEGER", Dialect::Sqlite),
    ] {
        assert_eq!(mismatches(from, to, d).len(), 1, "{from} -> {to} on {d}");
    }
}

#[test]
fn enum_and_domain_typed_columns_are_skipped() {
    let mut schema = typed_fk("order_status", "text");
    schema.insert_enum(EnumType {
        name: qn("public", "order_status"),
        values: vec!["new".into()],
    });
    assert!(rule_findings(&schema, Dialect::PostgreSql, Rule::FkTypeMismatch).is_empty());

    let mut schema = typed_fk("text", "public.email_address");
    schema.unrepresented.push(UnrepresentedObject {
        kind: "domain".into(),
        schema: "public".into(),
        name: "email_address".into(),
        table: None,
        detail: None,
    });
    assert!(rule_findings(&schema, Dialect::PostgreSql, Rule::FkTypeMismatch).is_empty());
}

#[test]
fn two_column_foreign_key_lists_both_mismatched_pairs_in_one_finding() {
    let parent = typed("parent", &[("a", "bigint"), ("b", "text")]);
    let child = with_fk(
        typed("child", &[("a", "integer"), ("b", "varchar(5)")]),
        &["a", "b"],
        "parent",
        &["a", "b"],
    );
    let found = rule_findings(
        &model(vec![parent, child]),
        Dialect::PostgreSql,
        Rule::FkTypeMismatch,
    );
    assert_eq!(found.len(), 1);
    let m = &found[0].message;
    assert!(m.contains("a integer references a bigint"), "{m}");
    assert!(m.contains("b varchar(5) references b text"), "{m}");
}

#[test]
fn foreign_key_to_a_table_outside_the_schema_is_skipped() {
    let child = with_fk(typed("child", &[("a", "integer")]), &["a"], "gone", &["id"]);
    assert!(
        rule_findings(
            &model(vec![child]),
            Dialect::PostgreSql,
            Rule::FkTypeMismatch
        )
        .is_empty()
    );
}

// ---------------------------------------------------------------- R4

#[test]
fn ae4_prefix_of_primary_key_reported_unique_and_other_methods_not() {
    let mut uq = index("uq_tenant", &["tenant_id"]);
    uq.unique = true;
    let mut gin = index("gin_tenant", &["tenant_id"]);
    gin.method = Some("gin".into());
    let mut t = with_pk(
        table("accounts", &["tenant_id", "id"]),
        &["tenant_id", "id"],
    );
    t.indexes = vec![index("idx_tenant", &["tenant_id"]), uq, gin];
    let found = rule_findings(&model(vec![t]), Dialect::PostgreSql, Rule::RedundantIndex);
    assert_eq!(index_names(&found), ["idx_tenant"]);
    let f = &found[0];
    assert!(
        f.message.contains("a prefix of the primary key"),
        "{}",
        f.message
    );
    assert_eq!(f.severity(), Severity::Info);
    assert_eq!(
        f.fix,
        Some(FixHint::DropIndex {
            name: "idx_tenant".into()
        })
    );
    assert_eq!(f.subject, Some(Subject::Index("idx_tenant".into())));
}

#[test]
fn identical_indexes_report_the_one_sorting_last() {
    let mut t = table("t", &["a", "b"]);
    t.indexes = vec![index("b_idx", &["a", "b"]), index("a_idx", &["a", "b"])];
    let found = rule_findings(&model(vec![t]), Dialect::PostgreSql, Rule::RedundantIndex);
    assert_eq!(index_names(&found), ["b_idx"]);
    assert!(
        found[0]
            .message
            .contains("an exact duplicate of index a_idx")
    );
}

#[test]
fn partial_indexes_are_never_reported_and_never_make_others_redundant() {
    let mut partial = index("p_idx", &["a", "b"]);
    partial.predicate = Some("a > 0".into());
    let mut partial_prefix = index("pp_idx", &["a"]);
    partial_prefix.predicate = Some("a > 0".into());
    let mut t = table("t", &["a", "b"]);
    t.indexes = vec![index("a_idx", &["a"]), partial, partial_prefix];
    assert!(rule_findings(&model(vec![t]), Dialect::PostgreSql, Rule::RedundantIndex).is_empty());
}

#[test]
fn unique_index_reported_only_when_equal_to_a_unique_key() {
    let mut eq = index("uq_eq", &["id"]);
    eq.unique = true;
    let t = with_pk(table("t", &["id", "x"]), &["id"]);
    let t = with_index(t, eq);
    let found = rule_findings(&model(vec![t]), Dialect::PostgreSql, Rule::RedundantIndex);
    assert_eq!(index_names(&found), ["uq_eq"]);

    let mut prefix = index("uq_prefix", &["a"]);
    prefix.unique = true;
    let t = with_index(with_pk(table("t", &["a", "b"]), &["a", "b"]), prefix);
    assert!(rule_findings(&model(vec![t]), Dialect::PostgreSql, Rule::RedundantIndex).is_empty());
}

#[test]
fn direction_matters_for_redundancy() {
    let mut t = table("t", &["a", "b"]);
    t.indexes = vec![
        index("desc_idx", &["a DESC", "b"]),
        index("asc_idx", &["a", "b"]),
    ];
    assert!(rule_findings(&model(vec![t]), Dialect::PostgreSql, Rule::RedundantIndex).is_empty());
}

#[test]
fn parse_only_and_catalog_methods_agree_on_sql_server_and_oracle() {
    for (dialect, catalog) in [
        (Dialect::SqlServer, "NONCLUSTERED"),
        (Dialect::Oracle, "NORMAL"),
        (Dialect::PostgreSql, "btree"),
        (Dialect::CockroachDb, "prefix"),
        (Dialect::MySql, "BTREE"),
    ] {
        let build = |method: Option<&str>| -> Vec<Finding> {
            let mut t = with_pk(table("t", &["id", "a"]), &["id"]);
            let mut ix = index("ix_id_a", &["id", "a"]);
            ix.method = method.map(str::to_owned);
            let mut prefix = index("ix_id", &["id"]);
            prefix.method = method.map(str::to_owned);
            t.indexes = vec![ix, prefix];
            rule_findings(&model(vec![t]), dialect, Rule::RedundantIndex)
        };
        let parse_only = build(None);
        assert_eq!(index_names(&parse_only), ["ix_id"], "{dialect}");
        assert_eq!(parse_only, build(Some(catalog)), "{dialect}");
    }
}

#[test]
fn clickhouse_skip_indexes_ignore_the_primary_key_and_compare_by_type() {
    let skip = |name: &str, ty: &str| {
        let mut ix = index(name, &["kind"]);
        ix.method = Some(ty.into());
        ix
    };
    let mut t = with_pk(table("events", &["kind", "ts"]), &["kind"]);
    t.indexes = vec![skip("kind_set", "set(100)"), skip("kind_minmax", "minmax")];
    assert!(
        rule_findings(
            &model(vec![t.clone()]),
            Dialect::ClickHouse,
            Rule::RedundantIndex
        )
        .is_empty()
    );
    t.indexes.push(skip("kind_set2", "set(100)"));
    let found = rule_findings(&model(vec![t]), Dialect::ClickHouse, Rule::RedundantIndex);
    assert_eq!(index_names(&found), ["kind_set2"]);
}

#[test]
fn non_unique_index_equal_to_a_unique_constraint_is_an_exact_duplicate() {
    let t = with_index(
        with_unique(table("users", &["email"]), &["email"]),
        index("users_email_idx", &["email"]),
    );
    let found = rule_findings(&model(vec![t]), Dialect::PostgreSql, Rule::RedundantIndex);
    assert_eq!(index_names(&found), ["users_email_idx"]);
    assert!(
        found[0]
            .message
            .contains("an exact duplicate of unique constraint")
    );
}

// ---------------------------------------------------------------- R5

#[test]
fn ae5_isolated_tables_only_once_the_schema_uses_foreign_keys() {
    let base = || {
        vec![
            table("orders", &["user_id"]),
            table("users", &["id"]),
            table("settings", &["k"]),
            view("report"),
        ]
    };
    let none = model(base());
    assert!(rule_findings(&none, Dialect::PostgreSql, Rule::IsolatedTable).is_empty());

    let mut tables = base();
    tables[0] = with_fk(tables[0].clone(), &["user_id"], "users", &["id"]);
    tables.push(with_fk(
        table("tree", &["parent"]),
        &["parent"],
        "tree",
        &["id"],
    ));
    let found = rule_findings(&model(tables), Dialect::PostgreSql, Rule::IsolatedTable);
    let names: Vec<&str> = found.iter().map(|f| f.table.name.as_str()).collect();
    assert_eq!(names, ["settings", "tree"]);
    assert_eq!(found[0].severity(), Severity::Info);
}

// ---------------------------------------------------------------- order

#[test]
fn findings_are_sorted_by_table_rule_and_object() {
    let a = with_fk(
        with_fk(table("a", &["x", "y"]), &["y"], "b", &["id"]),
        &["x"],
        "b",
        &["id"],
    );
    let b = table("b", &["id"]);
    let found = check(&model(vec![b, a]), Dialect::PostgreSql);
    let keys: Vec<(String, &str, SuppressionObject)> = found
        .iter()
        .map(|f| (f.table.name.clone(), f.rule.id(), f.object.clone()))
        .collect();
    assert_eq!(
        keys,
        [
            (
                "a".into(),
                "fk-without-index",
                SuppressionObject::Columns(strings(&["x"]))
            ),
            (
                "a".into(),
                "fk-without-index",
                SuppressionObject::Columns(strings(&["y"]))
            ),
            ("a".into(), "no-primary-key", SuppressionObject::Table),
            ("b".into(), "no-primary-key", SuppressionObject::Table),
        ]
    );
    assert!(of(&found, Rule::IsolatedTable).is_empty());
}

#[test]
fn rule_ids_round_trip() {
    for rule in Rule::ALL {
        assert_eq!(Rule::from_id(rule.id()), Some(rule));
    }
    assert_eq!(Rule::from_id("future-rule"), None);
}
