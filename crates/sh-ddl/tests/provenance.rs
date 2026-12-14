//! Migration provenance (U8 / KTD10): which unit created, altered or
//! dropped each table, following renames.

use std::collections::BTreeSet;
use std::path::PathBuf;

use sh_ddl::{
    Dialect, Provenance, QualifiedName, migration_provenance, migration_provenance_after,
    migration_provenance_in,
};

fn qn(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

fn set(names: &[QualifiedName]) -> BTreeSet<QualifiedName> {
    names.iter().cloned().collect()
}

fn pg(units: &[(&str, &str)]) -> Provenance {
    migration_provenance(units.iter().copied(), Dialect::PostgreSql)
}

/// The `-- migrate:up` section of a dbmate migration (sh-ddl does not
/// depend on sh-sources, which owns the real adapter).
fn up_section(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with("-- migrate:up") {
            inside = true;
        } else if trimmed.starts_with("-- migrate:down") {
            inside = false;
        } else if inside {
            out.push_str(line);
        }
    }
    out
}

/// `(file name, up SQL)` for every migration of `fixtures/dbmate-postgres`,
/// in file-name order.
fn dbmate_postgres_units() -> Vec<(String, String)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/dbmate-postgres/db/migrations");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "sql"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| {
            let id = p.file_name().unwrap().to_string_lossy().into_owned();
            (id, up_section(&std::fs::read_to_string(p).unwrap()))
        })
        .collect()
}

fn dbmate_postgres() -> Provenance {
    let units = dbmate_postgres_units();
    migration_provenance(
        units.iter().map(|(id, sql)| (id.as_str(), sql.as_str())),
        Dialect::PostgreSql,
    )
}

fn unit<'p>(p: &'p Provenance, id_suffix: &str) -> &'p sh_ddl::UnitProvenance {
    p.units
        .iter()
        .find(|u| u.id.ends_with(id_suffix))
        .unwrap_or_else(|| panic!("no unit ending in {id_suffix}"))
}

// ----- fixtures/dbmate-postgres ---------------------------------------------

#[test]
fn dbmate_units_are_reported_in_input_order() {
    let p = dbmate_postgres();
    let ids: Vec<&str> = p.units.iter().map(|u| u.id.as_str()).collect();
    assert_eq!(ids.len(), 7);
    assert_eq!(ids[0], "20240105090000_create_order_status_enum.sql");
    assert_eq!(ids[6], "20240105090600_index_orders_concurrently.sql");
    assert!(p.units.iter().all(|u| !u.parse_failed), "{:#?}", p.units);
}

#[test]
fn create_users_creates_public_users() {
    let p = dbmate_postgres();
    let u = unit(&p, "_create_users.sql");
    assert_eq!(u.created, set(&[qn("public", "users")]));
    assert!(u.dropped.is_empty());
    assert_eq!(
        p.created_in(&qn("public", "users")).map(|u| u.id.as_str()),
        Some("20240105090100_create_users.sql")
    );
}

#[test]
fn enum_only_unit_touches_no_table() {
    let p = dbmate_postgres();
    let u = unit(&p, "_create_order_status_enum.sql");
    assert!(u.created.is_empty() && u.altered.is_empty() && u.dropped.is_empty());
}

#[test]
fn create_sales_orders_creates_orders_and_order_items() {
    let p = dbmate_postgres();
    let u = unit(&p, "_create_sales_orders.sql");
    assert_eq!(
        u.created,
        set(&[qn("sales", "orders"), qn("sales", "order_items")])
    );
    // Referencing users from a new table does not alter users.
    assert!(u.altered.is_empty(), "{:?}", u.altered);
    for t in ["orders", "order_items"] {
        assert_eq!(
            p.created_in(&qn("sales", t)).map(|u| u.id.as_str()),
            Some("20240105090300_create_sales_orders.sql")
        );
    }
}

#[test]
fn quoted_mixed_case_table_keeps_its_case() {
    let p = dbmate_postgres();
    let u = unit(&p, "_create_audit_log.sql");
    assert_eq!(u.created, set(&[qn("public", "AuditLog")]));
}

#[test]
fn views_and_triggers_unit() {
    let p = dbmate_postgres();
    let u = unit(&p, "_create_views_and_triggers.sql");
    assert_eq!(
        u.created,
        set(&[qn("sales", "order_totals"), qn("sales", "daily_revenue")])
    );
    // The trigger attached to users is a change to users.
    assert_eq!(u.altered, set(&[qn("public", "users")]));
}

#[test]
fn index_orders_concurrently_alters_sales_orders() {
    let p = dbmate_postgres();
    let u = unit(&p, "_index_orders_concurrently.sql");
    assert!(u.created.is_empty());
    assert_eq!(u.altered, set(&[qn("sales", "orders")]));
    let origin = &p.tables[&qn("sales", "orders")];
    assert_eq!(origin.created_in, 3);
    assert_eq!(origin.altered_in, vec![6]);
    assert_eq!(
        p.tables_touched_by(6),
        vec![qn("sales", "orders")],
        "R14 selection for the index migration"
    );
}

#[test]
fn every_final_table_has_an_origin() {
    let p = dbmate_postgres();
    let names: BTreeSet<QualifiedName> = p.tables.keys().cloned().collect();
    assert_eq!(
        names,
        set(&[
            qn("public", "users"),
            qn("public", "AuditLog"),
            qn("sales", "orders"),
            qn("sales", "order_items"),
            qn("sales", "shipments"),
            qn("sales", "order_totals"),
            qn("sales", "daily_revenue"),
        ])
    );
}

// ----- identity: drop, recreate, rename -------------------------------------

#[test]
fn dropped_then_recreated_reports_the_later_creator() {
    let p = pg(&[
        ("1", "CREATE TABLE t (id int);"),
        ("2", "DROP TABLE t;"),
        ("3", "CREATE TABLE t (id bigint);"),
    ]);
    assert_eq!(p.units[1].dropped, set(&[qn("public", "t")]));
    assert!(p.units[1].created.is_empty() && p.units[1].altered.is_empty());
    assert_eq!(p.units[2].created, set(&[qn("public", "t")]));
    assert_eq!(p.created_in(&qn("public", "t")).unwrap().id, "3");
    assert!(p.tables[&qn("public", "t")].altered_in.is_empty());
}

#[test]
fn dropped_and_recreated_in_one_unit_is_a_new_table() {
    let p = pg(&[
        ("1", "CREATE TABLE t (id int);"),
        ("2", "DROP TABLE t; CREATE TABLE t (id int);"),
    ]);
    assert_eq!(p.units[1].dropped, set(&[qn("public", "t")]));
    assert_eq!(p.units[1].created, set(&[qn("public", "t")]));
    assert!(p.units[1].altered.is_empty());
    assert_eq!(p.tables[&qn("public", "t")].created_in, 1);
}

#[test]
fn rename_carries_identity_forward() {
    let p = pg(&[
        ("create", "CREATE TABLE orders_v1 (id int);"),
        ("rename", "ALTER TABLE orders_v1 RENAME TO orders;"),
    ]);
    assert_eq!(p.created_in(&qn("public", "orders")).unwrap().id, "create");
    assert_eq!(p.units[0].created, set(&[qn("public", "orders_v1")]));
    let renamer = &p.units[1];
    assert!(renamer.created.is_empty(), "{:?}", renamer.created);
    assert!(renamer.dropped.is_empty(), "{:?}", renamer.dropped);
    assert_eq!(renamer.altered, set(&[qn("public", "orders")]));
    assert_eq!(p.tables[&qn("public", "orders")].altered_in, vec![1]);
    // R14: selecting the creating unit selects the table under its final name.
    assert_eq!(p.tables_touched_by(0), vec![qn("public", "orders")]);
    assert!(!p.tables.contains_key(&qn("public", "orders_v1")));
}

#[test]
fn rename_chain_and_set_schema_follow_the_earliest_ancestor() {
    let p = pg(&[
        (
            "a",
            "CREATE SCHEMA archive; CREATE VIEW v AS SELECT 1 AS x;",
        ),
        ("b", "ALTER VIEW v RENAME TO v2;"),
        ("c", "ALTER VIEW v2 SET SCHEMA archive;"),
        ("d", "CREATE TABLE x (id int); ALTER TABLE x RENAME TO y;"),
        ("e", "ALTER TABLE y RENAME TO z; ALTER TABLE z RENAME TO w;"),
    ]);
    let v = &p.tables[&qn("archive", "v2")];
    assert_eq!(v.created_in, 0);
    assert_eq!(v.altered_in, vec![1, 2]);
    assert_eq!(p.units[2].altered, set(&[qn("archive", "v2")]));
    // Created and renamed in one unit: created under the name it ends with.
    assert_eq!(p.units[3].created, set(&[qn("public", "y")]));
    assert!(p.units[3].altered.is_empty());
    let w = &p.tables[&qn("public", "w")];
    assert_eq!(w.created_in, 3);
    assert_eq!(w.altered_in, vec![4]);
    assert_eq!(p.units[4].altered, set(&[qn("public", "w")]));
}

#[test]
fn renaming_a_referenced_table_does_not_alter_the_referencing_one() {
    let p = pg(&[
        (
            "1",
            "CREATE TABLE parent (id int PRIMARY KEY); \
             CREATE TABLE child (parent_id int REFERENCES parent (id));",
        ),
        ("2", "ALTER TABLE parent RENAME TO mother;"),
    ]);
    assert_eq!(p.units[1].altered, set(&[qn("public", "mother")]));
}

#[test]
fn schema_rename_moves_every_table_in_it() {
    let p = pg(&[
        ("1", "CREATE SCHEMA s; CREATE TABLE s.a (id int);"),
        ("2", "ALTER SCHEMA s RENAME TO t;"),
    ]);
    assert_eq!(p.tables[&qn("t", "a")].created_in, 0);
    assert_eq!(p.units[1].altered, set(&[qn("t", "a")]));
}

#[test]
fn rename_onto_an_existing_table_drops_the_replaced_one() {
    let p = pg(&[
        ("1", "CREATE TABLE a (id int); CREATE TABLE b (id int);"),
        ("2", "ALTER TABLE a RENAME TO b;"),
    ]);
    assert_eq!(p.units[1].dropped, set(&[qn("public", "b")]));
    assert_eq!(p.units[1].altered, set(&[qn("public", "b")]));
    assert_eq!(p.tables[&qn("public", "b")].created_in, 0);
}

#[test]
fn drop_schema_drops_its_tables_and_cascade_alters_referencing_tables() {
    let p = pg(&[
        (
            "1",
            "CREATE SCHEMA s; CREATE TABLE s.a (id int PRIMARY KEY); \
             CREATE TABLE b (a_id int REFERENCES s.a (id));",
        ),
        ("2", "DROP TABLE s.a CASCADE;"),
        ("3", "DROP SCHEMA s;"),
    ]);
    assert_eq!(p.units[1].dropped, set(&[qn("s", "a")]));
    assert_eq!(p.units[1].altered, set(&[qn("public", "b")]));
    assert!(p.units[2].dropped.is_empty());
}

#[test]
fn created_and_dropped_in_one_unit_leaves_no_trace() {
    let p = pg(&[("1", "CREATE TABLE scratch (id int); DROP TABLE scratch;")]);
    let u = &p.units[0];
    assert!(u.created.is_empty() && u.altered.is_empty() && u.dropped.is_empty());
    assert!(p.tables.is_empty());
}

#[test]
fn column_changes_and_comments_alter_the_table() {
    let p = pg(&[
        ("1", "CREATE TABLE t (id int);"),
        ("2", "ALTER TABLE t ADD COLUMN name text;"),
        ("3", "COMMENT ON TABLE t IS 'hi';"),
        ("4", "INSERT INTO t VALUES (1, 'x'); SELECT 1;"),
    ]);
    assert_eq!(p.tables[&qn("public", "t")].altered_in, vec![1, 2]);
    assert!(p.units[3].altered.is_empty());
}

// ----- failures, empty and duplicate input ----------------------------------

#[test]
fn unit_with_a_syntax_error_is_failed_and_later_units_still_contribute() {
    let p = pg(&[
        ("1", "CREATE TABLE a (id int);"),
        (
            "2",
            "CREATE TABLE b (id int);\nCREATE TABLEE oops (;\nCREATE TABLE c (id int);",
        ),
        (
            "3",
            "CREATE TABLE d (id int); ALTER TABLE a ADD COLUMN x int;",
        ),
    ]);
    let failed: Vec<&str> = p.failed_units().map(|u| u.id.as_str()).collect();
    assert_eq!(failed, vec!["2"]);
    let bad = &p.units[1];
    assert!(bad.parse_failed);
    assert_eq!(bad.warnings.len(), 1, "{:?}", bad.warnings);
    // Statement index and line are relative to the failing unit.
    assert_eq!(bad.warnings[0].statement_index, 1);
    assert_eq!(bad.warnings[0].line, 2);
    assert!(bad.warnings[0].message.contains("could not parse"));
    // Statements around the error still apply.
    assert_eq!(bad.created, set(&[qn("public", "b"), qn("public", "c")]));
    assert_eq!(p.units[2].created, set(&[qn("public", "d")]));
    assert_eq!(p.units[2].altered, set(&[qn("public", "a")]));
    assert!(!p.units[0].parse_failed && !p.units[2].parse_failed);
}

#[test]
fn parse_errors_hold_only_the_parse_failures() {
    // A warning from a statement that parsed (ALTER of a missing table)
    // comes before the unparsable statement.
    let p = pg(&[(
        "1",
        "ALTER TABLE missing ADD COLUMN x int;
CREATE TABLEE oops (;
CREATE TABLE ok (id int);",
    )]);
    let u = &p.units[0];
    assert!(u.parse_failed);
    assert_eq!(u.warnings.len(), 2, "{:?}", u.warnings);
    assert!(!u.warnings[0].message.contains("could not parse"));
    assert_eq!(u.parse_errors.len(), 1, "{:?}", u.parse_errors);
    assert_eq!(u.parse_errors[0], u.warnings[1]);
    assert!(u.parse_errors[0].message.contains("could not parse"));
    assert_eq!(u.parse_errors[0].line, 2);
    assert_eq!(u.created, set(&[qn("public", "ok")]));
}

#[test]
fn parse_errors_are_per_unit_and_cover_oversized_units() {
    let big = format!(
        "CREATE TABLE t (id int); --{}",
        "x".repeat(sh_ddl::MAX_DDL_BYTES)
    );
    let p = pg(&[
        ("big", &big),
        ("2", "ALTER TABLE missing ADD COLUMN x int;"),
        (
            "3",
            "CREATE TABLEE a (;
CREATE TABLEE b (;",
        ),
    ]);
    assert_eq!(p.units[0].parse_errors.len(), 1);
    assert_eq!(p.units[0].parse_errors[0].line, 0);
    assert!(p.units[1].parse_errors.is_empty());
    assert_eq!(p.units[1].warnings.len(), 1);
    assert_eq!(p.units[2].parse_errors.len(), 2);
    assert_eq!(p.units[2].parse_errors[1].line, 2);
}

#[test]
fn semantic_warnings_are_not_parse_failures() {
    let p = pg(&[("1", "ALTER TABLE missing ADD COLUMN x int;")]);
    assert!(!p.units[0].parse_failed);
    assert_eq!(p.units[0].warnings.len(), 1);
    assert!(p.units[0].parse_errors.is_empty());
    assert_eq!(p.failed_units().count(), 0);
}

#[test]
fn empty_input_gives_empty_provenance() {
    let p = pg(&[]);
    assert!(p.units.is_empty());
    assert!(p.tables.is_empty());
    assert!(p.created_in(&qn("public", "t")).is_none());
    assert!(p.tables_touched_by(0).is_empty());
    assert_eq!(p, Provenance::default());
}

#[test]
fn empty_unit_touches_nothing() {
    let p = pg(&[
        ("1", "CREATE TABLE t (id int);"),
        ("2", ""),
        ("3", "-- only a comment\n"),
    ]);
    for u in &p.units[1..] {
        assert!(u.created.is_empty() && u.altered.is_empty() && u.dropped.is_empty());
        assert!(!u.parse_failed && u.warnings.is_empty());
    }
}

#[test]
fn duplicate_units_are_reported_separately_and_the_first_creates() {
    let sql = "CREATE TABLE t (id int);";
    let p = pg(&[("same", sql), ("same", sql)]);
    assert_eq!(p.units.len(), 2);
    assert_eq!(p.units[0].created, set(&[qn("public", "t")]));
    // The repeat replaces t with an identical definition: no change.
    assert!(p.units[1].created.is_empty() && p.units[1].altered.is_empty());
    assert_eq!(p.units[1].warnings.len(), 1, "already exists");
    assert_eq!(p.tables[&qn("public", "t")].created_in, 0);
}

#[test]
fn session_state_carries_across_units() {
    let p = pg(&[
        ("1", "CREATE SCHEMA app; SET search_path TO app;"),
        ("2", "CREATE TABLE t (id int);"),
    ]);
    assert_eq!(p.units[1].created, set(&[qn("app", "t")]));
}

#[test]
fn oversized_unit_is_a_parse_failure() {
    let big = format!(
        "CREATE TABLE t (id int); --{}",
        "x".repeat(sh_ddl::MAX_DDL_BYTES)
    );
    let p = pg(&[("big", &big), ("2", "CREATE TABLE u (id int);")]);
    assert!(p.units[0].parse_failed);
    assert!(p.units[0].created.is_empty());
    assert_eq!(p.units[1].created, set(&[qn("public", "u")]));
}

#[test]
fn mysql_rename_table_follows_identity() {
    let p = migration_provenance(
        [
            ("1", "CREATE TABLE `Old` (id int);"),
            ("2", "RENAME TABLE `Old` TO `New`;"),
        ],
        Dialect::MySql,
    );
    assert_eq!(p.tables[&qn("", "New")].created_in, 0);
    assert_eq!(p.units[1].altered, set(&[qn("", "New")]));
}

// ----- default schema (executed Oracle snapshots) ----------------------------

/// Oracle migrations that leave the owner implicit, as an executed build
/// runs them (as the user `SCHEMAHOUSE`, which names the introspected
/// tables `SCHEMAHOUSE.*`).
const ORACLE_UNITS: [(&str, &str); 3] = [
    (
        "V1__customers.sql",
        "CREATE TABLE customers (id NUMBER PRIMARY KEY, name VARCHAR2(50));",
    ),
    (
        "V2__orders.sql",
        "CREATE TABLE orders (id NUMBER PRIMARY KEY,          customer_id NUMBER REFERENCES customers (id));
         CREATE TABLE app.audit (id NUMBER);",
    ),
    (
        "V3__alter_customers.sql",
        "ALTER TABLE customers ADD email VARCHAR2(100);",
    ),
];

#[test]
fn oracle_names_are_unqualified_without_a_default_schema() {
    let p = migration_provenance(ORACLE_UNITS, Dialect::Oracle);
    assert_eq!(p.tables[&qn("", "CUSTOMERS")].created_in, 0);
    assert!(!p.tables.contains_key(&qn("SCHEMAHOUSE", "CUSTOMERS")));
}

#[test]
fn oracle_default_schema_matches_executed_snapshot_names() {
    let p = migration_provenance_in(ORACLE_UNITS, Dialect::Oracle, Some("SCHEMAHOUSE"));
    // The names an executed (introspected) Oracle snapshot uses.
    let customers = qn("SCHEMAHOUSE", "CUSTOMERS");
    let orders = qn("SCHEMAHOUSE", "ORDERS");
    assert_eq!(
        p.created_in(&customers).map(|u| u.id.as_str()),
        Some("V1__customers.sql")
    );
    assert_eq!(
        p.tables[&customers].altered_in,
        vec![2],
        "{:#?}",
        p.units[2]
    );
    assert_eq!(
        p.created_in(&orders).map(|u| u.id.as_str()),
        Some("V2__orders.sql")
    );
    // Explicitly qualified names keep their schema.
    assert_eq!(p.tables[&qn("APP", "AUDIT")].created_in, 1);
    assert!(!p.tables.contains_key(&qn("", "CUSTOMERS")));
    assert!(p.units.iter().all(|u| !u.parse_failed), "{:#?}", p.units);
}

#[test]
fn a_default_schema_is_ignored_by_schemaless_dialects() {
    let p = migration_provenance_in(
        [("1", "CREATE TABLE t (id int);")],
        Dialect::MySql,
        Some("SCHEMAHOUSE"),
    );
    assert_eq!(p.tables[&qn("", "t")].created_in, 0);
}

// ----- table rebuilds (KTD1, R12) ---------------------------------------------

fn sqlite(units: &[(&str, &str)]) -> Provenance {
    migration_provenance(units.iter().copied(), Dialect::Sqlite)
}

/// AE5 as unit list: 0001 creates `users`, 0004 adds `created_at`, 0015
/// rebuilds `users` (index 14), with filler units in between.
fn sqlite_rebuild_units() -> Vec<(String, String)> {
    let mut units = vec![(
        "0001_users.sql".to_owned(),
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT);".to_owned(),
    )];
    for n in 2..=15 {
        let (id, sql) = match n {
            4 => (
                "0004_created_at.sql".to_owned(),
                "ALTER TABLE users ADD COLUMN created_at TEXT;".to_owned(),
            ),
            15 => (
                "0015_rebuild_users.sql".to_owned(),
                "CREATE TABLE users_new (id INTEGER PRIMARY KEY, name TEXT NOT NULL, \
                 created_at TEXT);
                 INSERT INTO users_new (id, name, created_at) SELECT id, name, created_at FROM users;
                 DROP TABLE users;
                 ALTER TABLE users_new RENAME TO users;"
                    .to_owned(),
            ),
            n => (format!("{n:04}_t{n}.sql"), format!("CREATE TABLE t{n} (id INTEGER);")),
        };
        units.push((id, sql));
    }
    units
}

#[test]
fn sqlite_rebuild_keeps_the_table_identity_ae5() {
    let units = sqlite_rebuild_units();
    let refs: Vec<(&str, &str)> = units
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let p = sqlite(&refs);
    let users = qn("", "users");
    let origin = &p.tables[&users];
    assert_eq!(origin.created_in, 0);
    assert!(origin.altered_in.contains(&14), "{:?}", origin.altered_in);
    assert_eq!(origin.altered_in, vec![3, 14]);
    let rebuild = &p.units[14];
    assert_eq!(rebuild.altered, set(std::slice::from_ref(&users)));
    assert!(rebuild.created.is_empty(), "{:?}", rebuild.created);
    assert!(rebuild.dropped.is_empty(), "{:?}", rebuild.dropped);
    assert!(!p.tables.contains_key(&qn("", "users_new")));
}

#[test]
fn mirror_rebuild_keeps_the_table_identity() {
    let p = pg(&[
        ("1", "CREATE TABLE users (id int);"),
        (
            "2",
            "ALTER TABLE users RENAME TO users_old; \
             CREATE TABLE users (id bigint); \
             DROP TABLE users_old;",
        ),
    ]);
    let users = qn("public", "users");
    assert_eq!(p.tables[&users].created_in, 0);
    assert_eq!(p.tables[&users].altered_in, vec![1]);
    let u = &p.units[1];
    assert_eq!(u.altered, set(std::slice::from_ref(&users)));
    assert!(u.created.is_empty() && u.dropped.is_empty(), "{u:#?}");
}

#[test]
fn rename_onto_a_name_dropped_in_an_earlier_unit_is_not_a_rebuild() {
    let p = pg(&[
        ("1", "CREATE TABLE users (id int);"),
        ("2", "DROP TABLE users;"),
        (
            "3",
            "CREATE TABLE users_new (id int); ALTER TABLE users_new RENAME TO users;",
        ),
    ]);
    let users = qn("public", "users");
    assert_eq!(p.units[1].dropped, set(std::slice::from_ref(&users)));
    assert_eq!(p.units[2].created, set(std::slice::from_ref(&users)));
    assert!(p.units[2].altered.is_empty());
    assert_eq!(p.tables[&users].created_in, 2);
}

#[test]
fn scratch_table_next_to_a_rebuild_leaves_no_trace() {
    let p = sqlite(&[
        ("1", "CREATE TABLE users (id INTEGER);"),
        (
            "2",
            "CREATE TABLE scratch (id INTEGER); \
             CREATE TABLE users_new (id INTEGER, email TEXT); \
             DROP TABLE users; \
             ALTER TABLE users_new RENAME TO users; \
             DROP TABLE scratch;",
        ),
    ]);
    let u = &p.units[1];
    assert_eq!(u.altered, set(&[qn("", "users")]));
    assert!(u.created.is_empty() && u.dropped.is_empty(), "{u:#?}");
    assert_eq!(p.tables.len(), 1);
    assert_eq!(p.tables[&qn("", "users")].created_in, 0);
}

#[test]
fn rebuild_in_a_unit_with_a_parse_failure_is_still_recorded() {
    let p = sqlite(&[
        ("1", "CREATE TABLE users (id INTEGER);"),
        (
            "2",
            "CREATE TABLE users_new (id INTEGER);
CREATE TABLEE oops (;
DROP TABLE users;
ALTER TABLE users_new RENAME TO users;",
        ),
    ]);
    let u = &p.units[1];
    assert!(u.parse_failed);
    assert_eq!(u.altered, set(&[qn("", "users")]));
    assert!(u.created.is_empty() && u.dropped.is_empty(), "{u:#?}");
    assert_eq!(p.tables[&qn("", "users")].created_in, 0);
}

#[test]
fn a_setup_script_runs_before_the_first_unit_without_being_a_unit() {
    // A tool preamble (Flyway's managed schemas) runs first; its session
    // state carries into the units, its warnings are not any unit's.
    let units = [(
        "V1__users.sql",
        "CREATE TABLE users (id int);\nCREATE TABLE (;",
    )];
    let p = migration_provenance_after(
        "CREATE SCHEMA app;\nSET search_path TO app;\nNOT SQL AT ALL;",
        units.iter().copied(),
        Dialect::PostgreSql,
        None,
    );
    assert_eq!(p.units.len(), 1);
    assert_eq!(p.units[0].created, set(&[qn("app", "users")]));
    assert!(p.units[0].parse_failed);
    // Only the unit's own parse error, on the unit's own line 2.
    assert_eq!(p.units[0].parse_errors.len(), 1);
    assert_eq!(p.units[0].parse_errors[0].line, 2);
    assert_eq!(p.units[0].warnings.len(), 1);
    // An empty setup is the plain replay.
    assert_eq!(
        migration_provenance_after("", units.iter().copied(), Dialect::PostgreSql, None),
        migration_provenance_in(units.iter().copied(), Dialect::PostgreSql, None)
    );
}
