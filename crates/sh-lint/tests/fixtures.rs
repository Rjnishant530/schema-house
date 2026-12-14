//! Every rule over the repository's fixture projects. Each expected finding
//! below was checked by hand against the fixture's migrations (Success
//! Criteria: a false positive is a bug).
//!
//! Executed schemas are the catalog goldens recorded by `sh-engine`'s Docker
//! tests; parse-only schemas come from `sh_ddl::parse_ddl`, as the app's
//! parse-only build does.

use std::path::{Path, PathBuf};

use std::time::{Duration, Instant};

use sh_lint::{Finding, Rule, check, partition};
use sh_model::{DiagramDoc, Dialect, SchemaModel, SuppressionObject, TableLayout};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The catalog golden `sh-engine` recorded from a real database.
fn executed(golden: &str) -> SchemaModel {
    let path = repo()
        .join("crates/sh-engine/tests/golden")
        .join(format!("{golden}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

/// The `.sql` files of `dir`, in file-name order, keeping only dbmate's
/// `-- migrate:up` sections.
fn migrations_sql(dir: &Path) -> String {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "sql"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| {
            let text = std::fs::read_to_string(p).unwrap();
            let up = text.split("-- migrate:down").next().unwrap();
            format!("{up}\n")
        })
        .collect()
}

fn parse_only(fixture: &str, dialect: Dialect) -> SchemaModel {
    let root = repo().join("fixtures").join(fixture);
    let dir = if root.join("db/migrations").is_dir() {
        root.join("db/migrations")
    } else {
        root
    };
    sh_ddl::parse_ddl(&migrations_sql(&dir), dialect).schema
}

/// `table rule object` lines, schema omitted (Oracle's parse-only replay
/// has no connecting user to put there).
fn lines(findings: &[Finding]) -> Vec<String> {
    findings
        .iter()
        .map(|f| {
            let object = match &f.object {
                SuppressionObject::Table => String::new(),
                SuppressionObject::Columns(c) => format!(" ({})", c.join(", ")),
                SuppressionObject::Index(n) => format!(" {n}"),
            };
            format!("{} {}{object}", f.table.name, f.rule.id())
        })
        .collect()
}

/// Checks one fixture both ways: the executed catalog and the parse-only
/// replay give exactly `expected` (R6, AE8).
fn assert_fixture(fixture: &str, golden: &str, dialect: Dialect, expected: &[&str]) {
    let executed = lines(&check(&executed(golden), dialect));
    assert_eq!(executed, expected, "{golden} (executed)");
    let parsed = lines(&check(&parse_only(fixture, dialect), dialect));
    assert_eq!(parsed, expected, "{fixture} (parse-only)");
}

#[test]
fn dbmate_postgres() {
    // `sales.orders.user_id` has only an index on `placed_at`; the
    // shipments FK has only a partial index and a hash index on other
    // columns. Every other FK leads an index or the primary key.
    assert_fixture(
        "dbmate-postgres",
        "postgres_dbmate",
        Dialect::PostgreSql,
        &[
            "orders fk-without-index (user_id)",
            "shipments fk-without-index (order_id, line_no)",
        ],
    );
}

#[test]
fn dbmate_sqlite() {
    // `book_tags.tag` is the second primary-key column; `loans` has only a
    // partial index on `borrower`.
    assert_fixture(
        "dbmate-sqlite",
        "sqlite_dbmate",
        Dialect::Sqlite,
        &[
            "book_tags fk-without-index (tag)",
            "loans fk-without-index (book_id, edition_no)",
        ],
    );
}

#[test]
fn dbmate_mysql_and_mariadb() {
    // InnoDB indexes foreign keys itself; the prefix and full-text indexes
    // on `products.name` are not redundant to anything.
    assert_fixture("dbmate-mysql", "mysql_dbmate", Dialect::MySql, &[]);
    assert_fixture("dbmate-mysql", "mariadb_dbmate", Dialect::MariaDb, &[]);
}

#[test]
fn plain_sql_cockroach() {
    // `events` declares no primary key (CockroachDB adds a hidden rowid)
    // and has no foreign key; `orders.user_id` leads an index.
    assert_fixture(
        "plain-sql-cockroach",
        "cockroach_plain_sql",
        Dialect::CockroachDb,
        &["events isolated-table", "events no-primary-key"],
    );
}

#[test]
fn plain_sql_mssql_oracle_and_clickhouse_are_clean() {
    assert_fixture(
        "plain-sql-mssql",
        "mssql_plain_sql",
        Dialect::SqlServer,
        &[],
    );
    assert_fixture("plain-sql-oracle", "oracle_plain_sql", Dialect::Oracle, &[]);
    assert_fixture(
        "plain-sql-clickhouse",
        "clickhouse_plain_sql",
        Dialect::ClickHouse,
        &[],
    );
}

#[test]
fn large_1000_reports_only_its_unindexed_foreign_keys() {
    // 1,500 `INTEGER REFERENCES tNNNN (id)` columns and no `CREATE INDEX`:
    // SQLite does not index referencing columns, so each is a true finding.
    let findings = check(&parse_only("large-1000", Dialect::Sqlite), Dialect::Sqlite);
    assert_eq!(findings.len(), 1500);
    assert!(findings.iter().all(|f| f.rule == Rule::FkWithoutIndex));
}

/// Success Criteria: findings within 200 ms on a 1,000-table schema in a
/// release build. A debug build (CI's `--ignored` Docker step runs one)
/// gets a looser bound, as `tests/canvas_perf.rs` does.
fn large_1000_budget() -> Duration {
    if cfg!(debug_assertions) {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(200)
    }
}

/// Run with `cargo test -p sh-lint --release -j 4 -- --ignored`.
#[test]
#[ignore = "timing; run in a release build"]
fn large_1000_check_and_partition_under_200_ms() {
    let schema = parse_only("large-1000", Dialect::Sqlite);
    let mut doc = DiagramDoc::new("dbmate", Some(Dialect::Sqlite));
    for name in schema.tables.keys() {
        doc.tables.insert(name.clone(), TableLayout::at(0, 0));
    }
    let start = Instant::now();
    let findings = check(&schema, Dialect::Sqlite);
    let split = partition(&findings, &doc);
    let elapsed = start.elapsed();
    assert_eq!(split.open.len(), 1500);
    let budget = large_1000_budget();
    println!("sh-lint large-1000: check + partition took {elapsed:?}");
    assert!(elapsed < budget, "took {elapsed:?}, budget {budget:?}");
}
