//! Schema history (history plan U2, U3): column identities and origins,
//! per-unit deltas, identity tracks and step states.

use std::collections::BTreeSet;

use sh_ddl::{
    ColumnChange, ColumnOrigin, Dialect, Provenance, QualifiedName, StepState, migration_provenance,
};

fn qn(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

fn names(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn run(units: &[(&str, &str)], dialect: Dialect) -> Provenance {
    migration_provenance(units.iter().copied(), dialect)
}

fn pg(units: &[(&str, &str)]) -> Provenance {
    run(units, Dialect::PostgreSql)
}

fn origin<'p>(p: &'p Provenance, table: &QualifiedName, column: &str) -> &'p ColumnOrigin {
    p.column_origin(table, column)
        .unwrap_or_else(|| panic!("no origin for {table}.{column}: {:#?}", p.columns))
}

fn change(unit: usize) -> ColumnChange {
    ColumnChange {
        unit,
        ..ColumnChange::default()
    }
}

/// AE2: 0001 creates `accounts`, 0007 adds `mail`, 0012 renames it.
const AE2: [(&str, &str); 3] = [
    (
        "0001_accounts.sql",
        "CREATE TABLE accounts (id int PRIMARY KEY);",
    ),
    (
        "0007_mail.sql",
        "ALTER TABLE accounts ADD COLUMN mail text;",
    ),
    (
        "0012_email.sql",
        "ALTER TABLE accounts RENAME COLUMN mail TO email;",
    ),
];

/// AE5 as unit list: 0001 creates `users`, 0004 adds `created_at`, 0015
/// (index 14) rebuilds `users` with `name` made NOT NULL and
/// `created_at` retyped.
fn sqlite_rebuild_units() -> Vec<(String, String)> {
    let mut units = Vec::new();
    for n in 1..=15 {
        let sql = match n {
            1 => "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT);".to_owned(),
            4 => "ALTER TABLE users ADD COLUMN created_at TEXT;".to_owned(),
            15 => "CREATE TABLE users_new (id INTEGER PRIMARY KEY, name TEXT NOT NULL, \
                   created_at INTEGER);
                   INSERT INTO users_new SELECT * FROM users;
                   DROP TABLE users;
                   ALTER TABLE users_new RENAME TO users;"
                .to_owned(),
            n => format!("CREATE TABLE t{n} (id INTEGER);"),
        };
        units.push((format!("{n:04}.sql"), sql));
    }
    units
}

fn sqlite_rebuild() -> Provenance {
    let units = sqlite_rebuild_units();
    migration_provenance(
        units.iter().map(|(a, b)| (a.as_str(), b.as_str())),
        Dialect::Sqlite,
    )
}

// ----- U2: column origins -----------------------------------------------------

#[test]
fn added_then_renamed_column_ae2() {
    let p = pg(&AE2);
    let accounts = qn("public", "accounts");
    let email = origin(&p, &accounts, "email");
    assert_eq!(email.added_in, 1);
    assert_eq!(email.added_as, "mail");
    assert_eq!(
        email.changes,
        vec![ColumnChange {
            renamed_from: Some("mail".to_owned()),
            ..change(2)
        }]
    );
    assert_eq!(p.units[1].columns_added[&accounts], names(&["mail"]));
    assert!(p.units[1].columns_changed.is_empty());
    assert_eq!(p.units[2].columns_changed[&accounts], names(&["email"]));
    assert!(p.units[2].columns_added.is_empty());
    assert!(p.column_origin(&accounts, "mail").is_none());
}

#[test]
fn columns_survive_a_rebuild_ae5() {
    let p = sqlite_rebuild();
    let users = qn("", "users");
    let created_at = origin(&p, &users, "created_at");
    assert_eq!(created_at.added_in, 3);
    assert_eq!(created_at.added_as, "created_at");
    assert_eq!(
        created_at.changes,
        vec![ColumnChange {
            type_changed: true,
            ..change(14)
        }]
    );
    let id = origin(&p, &users, "id");
    assert_eq!(id.added_in, 0);
    assert!(id.changes.is_empty(), "{:?}", id.changes);
    let name = origin(&p, &users, "name");
    assert_eq!(
        name.changes,
        vec![ColumnChange {
            nullability_changed: true,
            ..change(14)
        }]
    );
    assert_eq!(
        p.units[14].columns_changed[&users],
        names(&["created_at", "name"])
    );
    assert!(p.units[14].columns_added.is_empty());
}

#[test]
fn columns_created_with_the_table_share_its_origin() {
    let p = pg(&[
        ("1", "CREATE TABLE other (id int);"),
        ("2", "CREATE TABLE t (id int, name text);"),
    ]);
    let t = qn("public", "t");
    for c in ["id", "name"] {
        let o = origin(&p, &t, c);
        assert_eq!(o.added_in, p.tables[&t].created_in);
        assert_eq!(o.added_as, c);
        assert!(o.changes.is_empty());
    }
    // A created table's columns are not listed as added by the unit.
    assert!(p.units[1].columns_added.is_empty());
}

#[test]
fn alter_column_changes_record_their_kind() {
    let p = pg(&[
        ("1", "CREATE TABLE t (a int, b int, c int);"),
        ("2", "ALTER TABLE t ALTER COLUMN a SET NOT NULL;"),
        ("3", "ALTER TABLE t ALTER COLUMN b TYPE bigint;"),
        ("4", "ALTER TABLE t ALTER COLUMN c SET DEFAULT 7;"),
    ]);
    let t = qn("public", "t");
    assert_eq!(
        origin(&p, &t, "a").changes,
        vec![ColumnChange {
            nullability_changed: true,
            ..change(1)
        }]
    );
    assert_eq!(
        origin(&p, &t, "b").changes,
        vec![ColumnChange {
            type_changed: true,
            ..change(2)
        }]
    );
    assert_eq!(
        origin(&p, &t, "c").changes,
        vec![ColumnChange {
            default_changed: true,
            ..change(3)
        }]
    );
    assert_eq!(p.units[2].columns_changed[&t], names(&["b"]));
}

#[test]
fn mysql_change_column_is_a_rename_and_a_type_change() {
    let p = run(
        &[
            ("1", "CREATE TABLE t (a SMALLINT);"),
            ("2", "ALTER TABLE t CHANGE COLUMN a b INT;"),
        ],
        Dialect::MySql,
    );
    let t = qn("", "t");
    let b = origin(&p, &t, "b");
    assert_eq!(b.added_in, 0);
    assert_eq!(b.added_as, "a");
    assert_eq!(
        b.changes,
        vec![ColumnChange {
            renamed_from: Some("a".to_owned()),
            type_changed: true,
            ..change(1)
        }]
    );
}

#[test]
fn sql_server_sp_rename_column_is_a_rename() {
    let p = run(
        &[
            ("1", "CREATE TABLE t (a INT);"),
            ("2", "EXEC sp_rename 't.a', 'b', 'COLUMN';"),
        ],
        Dialect::SqlServer,
    );
    let t = qn("dbo", "t");
    let b = origin(&p, &t, "b");
    assert_eq!(b.added_as, "a");
    assert_eq!(
        b.changes,
        vec![ColumnChange {
            renamed_from: Some("a".to_owned()),
            ..change(1)
        }]
    );
}

#[test]
fn dropped_and_re_added_column_is_a_new_column() {
    let p = pg(&[
        ("1", "CREATE TABLE t (id int, x int);"),
        ("2", "ALTER TABLE t DROP COLUMN x;"),
        ("3", "ALTER TABLE t ADD COLUMN x int;"),
    ]);
    let t = qn("public", "t");
    let x = origin(&p, &t, "x");
    assert_eq!(x.added_in, 2);
    assert!(x.changes.is_empty());
    assert_eq!(p.units[2].columns_added[&t], names(&["x"]));
}

#[test]
fn column_rename_after_table_rename_in_one_unit_follows_identity() {
    let p = pg(&[
        ("1", "CREATE TABLE a (id int, x int);"),
        (
            "2",
            "ALTER TABLE a RENAME TO b; ALTER TABLE b RENAME COLUMN x TO y;",
        ),
    ]);
    let b = qn("public", "b");
    let y = origin(&p, &b, "y");
    assert_eq!(y.added_in, 0);
    assert_eq!(y.added_as, "x");
    assert_eq!(
        y.changes,
        vec![ColumnChange {
            renamed_from: Some("x".to_owned()),
            ..change(1)
        }]
    );
    assert_eq!(p.units[1].columns_changed[&b], names(&["y"]));
}

#[test]
fn views_have_no_column_origins() {
    let p = pg(&[
        (
            "1",
            "CREATE TABLE t (id int); CREATE VIEW v AS SELECT id FROM t;",
        ),
        ("2", "ALTER VIEW v RENAME COLUMN id TO ident;"),
    ]);
    assert!(p.columns.contains_key(&qn("public", "t")));
    assert!(
        !p.columns.contains_key(&qn("public", "v")),
        "{:#?}",
        p.columns
    );
    assert!(p.units[1].columns_changed.is_empty());
}

#[test]
fn empty_and_oversized_input_have_no_column_origins() {
    assert!(pg(&[]).columns.is_empty());
    let big = format!(
        "CREATE TABLE t (id int); --{}",
        "x".repeat(sh_ddl::MAX_DDL_BYTES)
    );
    let p = pg(&[("big", &big)]);
    assert!(p.columns.is_empty());
    assert!(p.units[0].columns_added.is_empty());
}

// ----- U3: step deltas, identity tracks and step states ----------------------

/// The `-- migrate:up` section of a dbmate migration.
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

/// `(file name, up SQL)` for every migration of `fixtures/dbmate-postgres`.
fn dbmate_postgres_units() -> Vec<(String, String)> {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/dbmate-postgres/db/migrations");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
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

fn provenance_of(units: &[(String, String)], dialect: Dialect) -> Provenance {
    migration_provenance(units.iter().map(|(a, b)| (a.as_str(), b.as_str())), dialect)
}

fn table_names(state: &StepState) -> BTreeSet<QualifiedName> {
    state.schema.tables.keys().cloned().collect()
}

#[test]
fn state_after_create_sales_orders_ae1() {
    let units = dbmate_postgres_units();
    let p = provenance_of(&units, Dialect::PostgreSql);
    let step = p
        .units
        .iter()
        .position(|u| u.id == "20240105090300_create_sales_orders.sql")
        .unwrap();
    let state = p.state_after(step);
    let expected: BTreeSet<QualifiedName> = [
        qn("public", "users"),
        qn("public", "AuditLog"),
        qn("sales", "orders"),
        qn("sales", "order_items"),
    ]
    .into_iter()
    .collect();
    assert_eq!(table_names(&state), expected);
    assert_eq!(
        state.identities.keys().cloned().collect::<BTreeSet<_>>(),
        expected
    );
    assert!(state.schema.schemas.contains("sales"));
    assert_eq!(
        p.units[step].created,
        [qn("sales", "orders"), qn("sales", "order_items")]
            .into_iter()
            .collect()
    );
}

#[test]
fn state_after_the_last_unit_equals_the_final_model() {
    let units = dbmate_postgres_units();
    let p = provenance_of(&units, Dialect::PostgreSql);
    let script: String = units.iter().map(|(_, sql)| format!("{sql}\n")).collect();
    let model = sh_ddl::parse_ddl(&script, Dialect::PostgreSql).schema;
    let state = p.state_after(units.len() - 1);
    assert_eq!(state.schema.tables, model.tables);
    let attached = |m: &sh_ddl::SchemaModel| -> Vec<_> {
        m.unrepresented
            .iter()
            .filter(|o| o.table.as_ref().is_some_and(|t| m.tables.contains_key(t)))
            .cloned()
            .collect()
    };
    assert_eq!(attached(&state.schema), attached(&model));
    // Past the last unit is the last state.
    assert_eq!(p.state_after(units.len() + 5), state);
}

/// AE3: `orders_v1` created in unit 3 and renamed to `orders` in unit 9;
/// `legacy_sessions` created in unit 2 and dropped in unit 20.
fn ae3() -> Provenance {
    let units: Vec<(String, String)> = (0..=20)
        .map(|n| {
            let sql = match n {
                2 => "CREATE TABLE legacy_sessions (id int);".to_owned(),
                3 => "CREATE TABLE orders_v1 (id int);".to_owned(),
                9 => "ALTER TABLE orders_v1 RENAME TO orders;".to_owned(),
                20 => "DROP TABLE legacy_sessions;".to_owned(),
                n => format!("CREATE TABLE t{n} (id int);"),
            };
            (format!("{n:04}.sql"), sql)
        })
        .collect();
    provenance_of(&units, Dialect::PostgreSql)
}

#[test]
fn identity_tracks_follow_renames_and_drops_ae3() {
    let p = ae3();
    let state = p.state_after(5);
    let orders_v1 = qn("public", "orders_v1");
    assert!(state.schema.tables.contains_key(&orders_v1));
    assert!(!state.schema.tables.contains_key(&qn("public", "orders")));
    let id = state.identities[&orders_v1];
    let track = &p.identities[id];
    assert_eq!(track.final_name(), Some(&qn("public", "orders")));
    assert_eq!(track.name_at(5), Some(&orders_v1));
    assert_eq!(track.name_at(2), None);
    assert_eq!(
        track.names,
        vec![(3, orders_v1.clone()), (9, qn("public", "orders"))]
    );
    assert_eq!(track.created_in, 3);
    assert_eq!(track.altered_in, vec![9]);
    assert_eq!(track.ended_in, None);

    let legacy = state.identities[&qn("public", "legacy_sessions")];
    let track = &p.identities[legacy];
    assert_eq!(track.ended_in, Some(20));
    assert_eq!(track.final_name(), None);
    assert_eq!(track.name_at(20), None);
    assert!(p.units[20].delta.ended.contains(&legacy));
    assert!(!p.state_after(20).identities.values().any(|&i| i == legacy));
}

#[test]
fn renaming_a_referenced_table_changes_the_referencing_state_but_not_its_marks() {
    let p = pg(&[
        (
            "1",
            "CREATE TABLE parent (id int PRIMARY KEY); \
             CREATE TABLE child (parent_id int REFERENCES parent (id));",
        ),
        ("2", "ALTER TABLE parent RENAME TO mother;"),
    ]);
    let child = qn("public", "child");
    let child_id = p.state_after(0).identities[&child];
    assert!(p.units[1].delta.changed.contains_key(&child_id));
    assert!(!p.units[1].altered.contains(&child));
    let state = p.state_after(1);
    assert_eq!(
        state.schema.tables[&child].foreign_keys[0].referenced_table,
        qn("public", "mother")
    );
    // An unchanged table is not in the delta.
    let p = pg(&[
        ("1", "CREATE TABLE a (id int); CREATE TABLE b (id int);"),
        ("2", "ALTER TABLE a ADD COLUMN x int;"),
    ]);
    assert_eq!(p.units[1].delta.changed.len(), 1);
    assert!(p.units[1].delta.ended.is_empty());
}

#[test]
fn folding_an_empty_timeline_gives_an_empty_schema() {
    let p = pg(&[]);
    let state = p.state_after(0);
    assert!(state.schema.tables.is_empty());
    assert!(state.identities.is_empty());
    assert!(p.identities.is_empty());
}

#[test]
fn table_before_a_rename_unit_already_has_the_new_column_name() {
    let p = pg(&AE2);
    let accounts = qn("public", "accounts");
    let id = p.state_after(2).identities[&accounts];
    let before = p.table_before(2, id).unwrap();
    assert!(before.column("email").is_some(), "{before:#?}");
    assert!(before.column("mail").is_none());
    let step = &p.state_after(2).schema.tables[&accounts];
    let change = sh_model::diff_table(&before, step);
    assert!(change.columns.is_empty(), "{change:#?}");
    assert_eq!(
        p.units[2].column_renames[&accounts],
        [("mail".to_owned(), "email".to_owned())]
            .into_iter()
            .collect()
    );
    // Before the table existed there is nothing.
    assert_eq!(p.table_before(0, id), None);
    // Before the unit that added `mail`, it has only `id`.
    let before_add = p.table_before(1, id).unwrap();
    let cols: Vec<&str> = before_add.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(cols, vec!["id"]);
}

#[test]
fn table_before_follows_renames_through_keys_and_indexes() {
    let p = pg(&[
        (
            "1",
            "CREATE TABLE t (a int PRIMARY KEY, b int, c int UNIQUE); \
             CREATE INDEX t_b ON t (b DESC);",
        ),
        (
            "2",
            "ALTER TABLE t RENAME COLUMN a TO aa; ALTER TABLE t RENAME COLUMN b TO bb; \
             ALTER TABLE t RENAME COLUMN c TO cc;",
        ),
    ]);
    let t = qn("public", "t");
    let id = p.state_after(1).identities[&t];
    let before = p.table_before(1, id).unwrap();
    let step = &p.state_after(1).schema.tables[&t];
    let mut before = before;
    before.normalize();
    let change = sh_model::diff_table(&before, step);
    assert!(change.is_empty(), "{change:#?}");
}

#[test]
fn table_before_renames_index_entries_of_columns_with_spaces() {
    let p = pg(&[
        (
            "1",
            "CREATE TABLE t (\"first name\" text, last text); \
             CREATE INDEX t_n ON t (\"first name\" DESC, last);",
        ),
        (
            "2",
            "ALTER TABLE t RENAME COLUMN \"first name\" TO \"given name\";",
        ),
    ]);
    let t = qn("public", "t");
    let id = p.state_after(1).identities[&t];
    let mut before = p.table_before(1, id).unwrap();
    before.normalize();
    let step = &p.state_after(1).schema.tables[&t];
    let change = sh_model::diff_table(&before, step);
    assert!(change.is_empty(), "{change:#?}");
}

// ----- U3 perf: 1,000 tables over 300 units ----------------------------------

const PERF_TABLES: usize = 1000;
const PERF_UNITS: usize = 300;

fn perf_name(i: usize) -> String {
    format!("t{i:04}")
}

/// The `tests/canvas_perf.rs` schema (1,000 tables, 1,500 foreign keys),
/// created over the first 200 units, then 100 units mixing `ADD COLUMN`,
/// `ALTER COLUMN` and table renames.
fn perf_units() -> Vec<(String, String)> {
    let per_unit = PERF_TABLES / 200;
    let mut units = Vec::new();
    for u in 0..200 {
        let mut sql = String::new();
        for i in u * per_unit..(u + 1) * per_unit {
            let mut cols = vec![
                "id INTEGER PRIMARY KEY".to_owned(),
                "name TEXT NOT NULL".to_owned(),
                "created_at TEXT".to_owned(),
            ];
            if i % 3 == 0 {
                cols.push("amount_cents INTEGER NOT NULL DEFAULT 0".to_owned());
            }
            let mut targets = Vec::new();
            if i >= 1 {
                targets.push(i / 2);
            }
            if (2..=502).contains(&i) {
                targets.push(i - 2);
            }
            for (k, t) in targets.into_iter().enumerate() {
                cols.push(format!(
                    "ref{k}_id INTEGER REFERENCES {} (id)",
                    perf_name(t)
                ));
            }
            sql.push_str(&format!(
                "CREATE TABLE {} ({});\n",
                perf_name(i),
                cols.join(", ")
            ));
        }
        units.push((format!("{u:04}_create.sql"), sql));
    }
    for u in 200..PERF_UNITS {
        let i = (u - 200) * 7;
        let sql = match u % 3 {
            0 => format!("ALTER TABLE {} ADD COLUMN extra_{u} TEXT;", perf_name(i)),
            1 => format!(
                "ALTER TABLE {} ALTER COLUMN created_at SET NOT NULL;",
                perf_name(i)
            ),
            _ => format!(
                "ALTER TABLE {} RENAME TO {}_renamed;",
                perf_name(i),
                perf_name(i)
            ),
        };
        units.push((format!("{u:04}_change.sql"), sql));
    }
    units
}

#[test]
fn perf_timeline_builds_and_folds_quickly() {
    let units = perf_units();
    let started = std::time::Instant::now();
    let p = provenance_of(&units, Dialect::PostgreSql);
    let build = started.elapsed();
    assert_eq!(p.units.len(), PERF_UNITS);
    assert_eq!(p.tables.len(), PERF_TABLES);
    assert!(p.units.iter().all(|u| !u.parse_failed));

    let mut slowest = std::time::Duration::ZERO;
    for step in [0, 99, 199, 250, PERF_UNITS - 1] {
        let started = std::time::Instant::now();
        let state = p.state_after(step);
        slowest = slowest.max(started.elapsed());
        assert!(!state.schema.tables.is_empty());
    }
    assert_eq!(
        p.state_after(PERF_UNITS - 1).schema.tables.len(),
        PERF_TABLES
    );
    eprintln!("perf: provenance build {build:?}, slowest fold {slowest:?}");
    // Timing is asserted for optimized builds only. The build bound is
    // about 3.5 times the first measurement (1.4 s).
    if !cfg!(debug_assertions) {
        assert!(slowest.as_millis() < 50, "fold took {slowest:?}");
        assert!(build.as_millis() < 5000, "provenance build took {build:?}");
    }
}
