//! Copy-only index fix SQL (schema-lint R19, KTD10).

use sh_export::{create_index_sql, drop_index_sql};
use sh_model::{Column, Dialect, Index, QualifiedName, Table};

fn orders(schema: &str) -> Table {
    let mut t = Table::new(QualifiedName::new(schema, "orders"));
    t.columns = vec![
        Column::new("id", "integer"),
        Column::new("customer_id", "integer"),
    ];
    t
}

/// The table name as the dialect's catalog keys it.
fn schema_of(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Oracle => "APP",
        d => d.default_schema().unwrap_or_default(),
    }
}

#[test]
fn create_index_per_dialect() {
    let expected = [
        (
            Dialect::PostgreSql,
            r#"CREATE INDEX "idx_orders_customer_id" ON "public"."orders" ("customer_id");"#,
        ),
        (
            Dialect::CockroachDb,
            r#"CREATE INDEX "idx_orders_customer_id" ON "public"."orders" ("customer_id");"#,
        ),
        (
            Dialect::MySql,
            "CREATE INDEX `idx_orders_customer_id` ON `orders` (`customer_id`);",
        ),
        (
            Dialect::MariaDb,
            "CREATE INDEX `idx_orders_customer_id` ON `orders` (`customer_id`);",
        ),
        (
            Dialect::Sqlite,
            r#"CREATE INDEX "idx_orders_customer_id" ON "orders" ("customer_id");"#,
        ),
        (
            Dialect::SqlServer,
            "CREATE INDEX [idx_orders_customer_id] ON [dbo].[orders] ([customer_id]);",
        ),
        (
            Dialect::Oracle,
            r#"CREATE INDEX "idx_orders_customer_id" ON "APP"."orders" ("customer_id");"#,
        ),
        (
            Dialect::ClickHouse,
            "ALTER TABLE `orders` ADD INDEX `idx_orders_customer_id` (`customer_id`) \
             TYPE minmax GRANULARITY 1;",
        ),
    ];
    assert_eq!(expected.len(), Dialect::ALL.len());
    for (dialect, sql) in expected {
        let table = orders(schema_of(dialect));
        assert_eq!(
            create_index_sql(dialect, &table, &["customer_id".to_owned()]),
            sql,
            "{dialect}"
        );
    }
}

#[test]
fn drop_index_per_dialect() {
    let expected = [
        (
            Dialect::PostgreSql,
            r#"DROP INDEX "public"."idx_orders_user";"#,
        ),
        (
            Dialect::CockroachDb,
            r#"DROP INDEX "public"."orders"@"idx_orders_user";"#,
        ),
        (Dialect::MySql, "DROP INDEX `idx_orders_user` ON `orders`;"),
        (
            Dialect::MariaDb,
            "DROP INDEX `idx_orders_user` ON `orders`;",
        ),
        (Dialect::Sqlite, r#"DROP INDEX "idx_orders_user";"#),
        (
            Dialect::SqlServer,
            "DROP INDEX [idx_orders_user] ON [dbo].[orders];",
        ),
        (Dialect::Oracle, r#"DROP INDEX "APP"."idx_orders_user";"#),
        (
            Dialect::ClickHouse,
            "ALTER TABLE `orders` DROP INDEX `idx_orders_user`;",
        ),
    ];
    for (dialect, sql) in expected {
        let table = QualifiedName::new(schema_of(dialect), "orders");
        assert_eq!(
            drop_index_sql(dialect, &table, "idx_orders_user"),
            sql,
            "{dialect}"
        );
    }
}

#[test]
fn multi_column_name_joins_columns() {
    let mut t = orders("public");
    t.columns.push(Column::new("placed_at", "date"));
    assert_eq!(
        create_index_sql(
            Dialect::PostgreSql,
            &t,
            &["customer_id".to_owned(), "placed_at".to_owned()]
        ),
        r#"CREATE INDEX "idx_orders_customer_id_placed_at" ON "public"."orders" ("customer_id", "placed_at");"#
    );
}

/// The quoted index name of a `CREATE INDEX` statement.
fn index_name(sql: &str) -> &str {
    let start = sql.find('"').unwrap() + 1;
    let end = start + sql[start..].find('"').unwrap();
    &sql[start..end]
}

#[test]
fn long_names_are_cut_to_the_limit_with_a_stable_hash() {
    let column = "c".repeat(55); // idx_orders_ + 55 = 66 characters
    let mut t = orders("public");
    t.columns.push(Column::new(column.clone(), "integer"));
    let sql = create_index_sql(Dialect::PostgreSql, &t, std::slice::from_ref(&column));
    let name = index_name(&sql);
    assert_eq!(name.len(), 63, "{name}");
    assert!(name.starts_with("idx_orders_ccc"), "{name}");
    let (_, hash) = name.rsplit_once('_').unwrap();
    assert_eq!(hash.len(), 8);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()), "{name}");
    assert_eq!(
        create_index_sql(Dialect::PostgreSql, &t, std::slice::from_ref(&column)),
        sql,
        "same input, same name"
    );

    let other = "c".repeat(54) + "d";
    t.columns.push(Column::new(other.clone(), "integer"));
    let other_sql = create_index_sql(Dialect::PostgreSql, &t, &[other]);
    assert_ne!(
        index_name(&other_sql),
        name,
        "different input, different hash"
    );

    // SQL Server allows 128 characters: no cut.
    let mut t = orders("dbo");
    t.columns.push(Column::new(column.clone(), "integer"));
    let sql = create_index_sql(Dialect::SqlServer, &t, std::slice::from_ref(&column));
    assert!(sql.contains(&format!("[idx_orders_{column}]")), "{sql}");
}

#[test]
fn multibyte_names_are_cut_on_a_character_boundary() {
    let column = "é".repeat(40); // 80 bytes
    let mut t = orders("public");
    t.columns.push(Column::new(column.clone(), "integer"));
    let sql = create_index_sql(Dialect::PostgreSql, &t, &[column]);
    let name = index_name(&sql);
    assert!(name.len() <= 63, "{name}");
}

#[test]
fn a_taken_name_gets_a_number() {
    let mut t = orders("public");
    let taken = |name: &str| Index {
        name: name.into(),
        columns: vec!["customer_id".into()],
        unique: false,
        method: None,
        predicate: None,
    };
    t.indexes.push(taken("idx_orders_customer_id"));
    let sql = create_index_sql(Dialect::PostgreSql, &t, &["customer_id".to_owned()]);
    assert!(sql.contains(r#""idx_orders_customer_id_2""#), "{sql}");
    t.indexes.push(taken("IDX_ORDERS_CUSTOMER_ID_2"));
    let sql = create_index_sql(Dialect::PostgreSql, &t, &["customer_id".to_owned()]);
    assert!(sql.contains(r#""idx_orders_customer_id_3""#), "{sql}");
}

#[test]
fn identifiers_needing_quotes_are_quoted() {
    let mut t = Table::new(QualifiedName::new("Sales Data", "Order Lines"));
    t.columns = vec![Column::new("Customer \"Ref\"", "integer")];
    assert_eq!(
        create_index_sql(Dialect::PostgreSql, &t, &["Customer \"Ref\"".to_owned()]),
        r#"CREATE INDEX "idx_Order Lines_Customer ""Ref""" ON "Sales Data"."Order Lines" ("Customer ""Ref""");"#
    );
    assert_eq!(
        drop_index_sql(Dialect::PostgreSql, &t.name, "Odd \"Name\""),
        r#"DROP INDEX "Sales Data"."Odd ""Name""";"#
    );
    let t = QualifiedName::new("", "we`ird");
    assert_eq!(
        drop_index_sql(Dialect::MySql, &t, "ix`1"),
        "DROP INDEX `ix``1` ON `we``ird`;"
    );
}
