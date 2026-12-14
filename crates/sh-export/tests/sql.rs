//! SQL export: golden files, parse_ddl round trips and statement ordering (U16).

use std::path::PathBuf;

use sh_ddl::parse_ddl;
use sh_export::export_sql;
use sh_model::{
    Column, Dialect, EnumType, ForeignKey, PrimaryKey, QualifiedName, SchemaModel, Table,
    UnrepresentedObject,
};

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/sql")
}

/// The model of `golden/sql/<file>.input.sql`, asserting it parses cleanly.
fn source_model(file: &str, dialect: Dialect) -> SchemaModel {
    let sql =
        std::fs::read_to_string(golden_dir().join(format!("{file}.input.sql"))).expect("fixture");
    let r = parse_ddl(&sql, dialect);
    assert!(r.warnings.is_empty(), "fixture warnings: {:#?}", r.warnings);
    r.schema
}

/// Compares `actual` with `golden/sql/<file>.sql`; `UPDATE_GOLDEN=1` rewrites it.
fn check_golden(file: &str, actual: &str) {
    let path = golden_dir().join(format!("{file}.sql"));
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, actual).expect("write golden");
    }
    let expected = std::fs::read_to_string(&path)
        .expect("golden file (run with UPDATE_GOLDEN=1 to create)")
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "golden mismatch for {file}");
}

/// `parse_ddl(export_sql(m, d), d).schema == m`, with no warnings.
fn assert_round_trip(model: &SchemaModel, dialect: Dialect) -> String {
    let sql = export_sql(model, dialect);
    let back = parse_ddl(&sql, dialect);
    assert!(
        back.warnings.is_empty(),
        "re-parse warnings: {:#?}\n{sql}",
        back.warnings
    );
    if back.schema != *model {
        for (name, t) in &model.tables {
            assert_eq!(back.schema.tables.get(name), Some(t), "table {name}\n{sql}");
        }
        assert_eq!(back.schema, *model, "{sql}");
    }
    sql
}

fn pos(haystack: &str, needle: &str) -> usize {
    haystack
        .find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not found in:\n{haystack}"))
}

#[test]
fn postgresql_round_trips_and_matches_golden() {
    let model = source_model("postgresql", Dialect::PostgreSql);
    let sql = assert_round_trip(&model, Dialect::PostgreSql);
    check_golden("postgresql", &sql);
}

#[test]
fn mysql_round_trips_and_matches_golden() {
    let model = source_model("mysql", Dialect::MySql);
    let sql = assert_round_trip(&model, Dialect::MySql);
    check_golden("mysql", &sql);
}

#[test]
fn mariadb_uses_the_mysql_generator_and_round_trips() {
    let model = source_model("mysql", Dialect::MariaDb);
    let sql = assert_round_trip(&model, Dialect::MariaDb);
    assert!(sql.contains("`users`"));
}

#[test]
fn sqlite_round_trips_and_matches_golden() {
    let model = source_model("sqlite", Dialect::Sqlite);
    let sql = assert_round_trip(&model, Dialect::Sqlite);
    check_golden("sqlite", &sql);
}

#[test]
fn cyclic_foreign_keys_export_tables_first_then_alter_table() {
    for dialect in [Dialect::PostgreSql, Dialect::MySql] {
        let model = source_model(
            if dialect == Dialect::MySql {
                "mysql"
            } else {
                "postgresql"
            },
            dialect,
        );
        let sql = export_sql(&model, dialect);
        let q = |s: &str| {
            if dialect == Dialect::MySql {
                format!("`{s}`")
            } else {
                format!("\"public\".\"{s}\"")
            }
        };
        let create_a = pos(&sql, &format!("CREATE TABLE {} (", q("a")));
        let create_b = pos(&sql, &format!("CREATE TABLE {} (", q("b")));
        let alter = pos(&sql, &format!("ALTER TABLE {} ADD", q("a")));
        assert!(create_a < create_b && create_b < alter, "{sql}");
        // b -> a can be declared inline because a already exists; only the
        // back-reference is deferred.
        assert_eq!(sql.matches("ALTER TABLE").count(), 1, "{sql}");
        // Indexes come after every table and before the deferred foreign keys.
        let last_create = sql.rfind("CREATE TABLE").expect("tables");
        let first_index = sql.find("CREATE INDEX").expect("index");
        assert!(last_create < first_index && first_index < alter, "{sql}");
    }
}

#[test]
fn sqlite_declares_cyclic_foreign_keys_inline() {
    let model = source_model("sqlite", Dialect::Sqlite);
    let sql = export_sql(&model, Dialect::Sqlite);
    assert!(!sql.contains("ALTER TABLE"), "{sql}");
    let create_a = pos(&sql, "CREATE TABLE \"a\" (");
    let a_body = &sql[create_a..];
    assert!(
        a_body[..a_body.find(");").unwrap()].contains("REFERENCES \"b\""),
        "{sql}"
    );
}

#[test]
fn tables_follow_their_foreign_key_targets() {
    let mut m = SchemaModel::new();
    // Names chosen so that alphabetical order is the reverse of dependency order.
    let mut child = Table::new(QualifiedName::unqualified("a_child"));
    child.columns.push(Column::new("p", "INT"));
    child.foreign_keys.push(ForeignKey {
        name: None,
        columns: vec!["p".into()],
        referenced_table: QualifiedName::unqualified("z_parent"),
        referenced_columns: vec!["id".into()],
        on_delete: Default::default(),
        on_update: Default::default(),
    });
    let mut parent = Table::new(QualifiedName::unqualified("z_parent"));
    parent.columns.push(Column {
        nullable: false,
        ..Column::new("id", "INT")
    });
    parent.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["id".into()],
    });
    m.insert_table(child);
    m.insert_table(parent);
    for dialect in [Dialect::Sqlite, Dialect::MySql] {
        let sql = assert_round_trip(&m, dialect);
        assert!(
            pos(&sql, "z_parent") < pos(&sql, "a_child"),
            "{dialect}: {sql}"
        );
        assert!(!sql.contains("ALTER TABLE"), "{dialect}: {sql}");
    }
}

#[test]
fn export_is_deterministic() {
    let model = source_model("postgresql", Dialect::PostgreSql);
    for dialect in Dialect::ALL {
        assert_eq!(export_sql(&model, dialect), export_sql(&model, dialect));
    }
}

#[test]
fn identifiers_and_strings_are_escaped() {
    let mut m = SchemaModel::new();
    let mut t = Table::new(QualifiedName::new("public", "we\"ird`name]"));
    let mut c = Column::new("it's", "TEXT");
    c.comment = Some("x'; DROP TABLE users; --".into());
    t.columns.push(c);
    t.comment = Some("line1\nline2 \\ end".into());
    m.insert_table(t);

    let pg = assert_round_trip(&m, Dialect::PostgreSql);
    assert!(pg.contains("\"we\"\"ird`name]\""), "{pg}");
    assert!(pg.contains("'x''; DROP TABLE users; --'"), "{pg}");

    let mut my = m.clone();
    let t = my.tables.pop_first().unwrap().1;
    my.insert_table(Table {
        name: QualifiedName::unqualified(t.name.name.clone()),
        ..t
    });
    my.schemas.clear();
    my.schemas.insert(String::new());
    let mysql = assert_round_trip(&my, Dialect::MySql);
    assert!(mysql.contains("`we\"ird``name]`"), "{mysql}");
    assert!(mysql.contains("\\\\ end"), "{mysql}");

    let mssql = export_sql(&m, Dialect::SqlServer);
    assert!(mssql.contains("[we\"ird`name]]]"), "{mssql}");
}

#[test]
fn unsupported_objects_become_single_line_comments() {
    let mut m = SchemaModel::new();
    m.insert_enum(EnumType {
        name: QualifiedName::unqualified("mood"),
        values: vec!["a".into(), "b".into()],
    });
    m.unrepresented.push(UnrepresentedObject {
        kind: "trigger".into(),
        schema: String::new(),
        name: "evil\nDROP TABLE x".into(),
        table: None,
        detail: None,
    });
    let sql = export_sql(&m, Dialect::Sqlite);
    for line in sql.lines() {
        assert!(
            line.is_empty() || line.starts_with("--") || line.ends_with(';'),
            "{line:?}\n{sql}"
        );
    }
    assert!(
        sql.contains("-- not exported: trigger evil DROP TABLE x"),
        "{sql}"
    );
}

#[test]
fn best_effort_dialects_produce_ddl() {
    let model = source_model("postgresql", Dialect::PostgreSql);
    let ch = export_sql(&model, Dialect::ClickHouse);
    assert!(ch.contains("ENGINE = MergeTree"), "{ch}");
    assert!(!ch.contains("ALTER TABLE"), "{ch}");
    let mssql = export_sql(&model, Dialect::SqlServer);
    assert!(mssql.contains("CREATE TABLE [public].[users]"), "{mssql}");
    let ora = export_sql(&model, Dialect::Oracle);
    assert!(ora.contains("COMMENT ON TABLE"), "{ora}");
    let crdb = export_sql(&model, Dialect::CockroachDb);
    assert!(crdb.contains("CREATE TYPE \"public\".\"mood\""), "{crdb}");
}

#[test]
fn empty_model_exports_only_the_header() {
    let sql = export_sql(&SchemaModel::new(), Dialect::PostgreSql);
    assert_eq!(sql, "-- Generated by SchemaHouse for PostgreSQL.\n");
    assert_eq!(
        parse_ddl(&sql, Dialect::PostgreSql).schema,
        SchemaModel::new()
    );
}

#[test]
fn sqlite_export_executes_in_a_real_sqlite() {
    let model = source_model("sqlite", Dialect::Sqlite);
    let sql = export_sql(&model, Dialect::Sqlite);
    let conn = rusqlite::Connection::open_in_memory().expect("sqlite");
    conn.execute_batch("PRAGMA foreign_keys = ON;")
        .expect("pragma");
    conn.execute_batch(&sql)
        .unwrap_or_else(|e| panic!("{e}\n{sql}"));
    // The cyclic pair exists and enforces its references.
    conn.execute_batch("INSERT INTO a (id) VALUES (1); INSERT INTO b (id, a_id) VALUES (1, 1);")
        .expect("valid rows");
    assert!(
        conn.execute_batch("INSERT INTO b (id, a_id) VALUES (2, 99);")
            .is_err()
    );
    // AUTOINCREMENT survived (sqlite_sequence exists only with it).
    conn.execute_batch("INSERT INTO users (email) VALUES ('x@example.com');")
        .expect("insert");
    let seq: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_sequence WHERE name = 'users'",
            [],
            |r| r.get(0),
        )
        .expect("sqlite_sequence");
    assert_eq!(seq, 1);
}

/// A `NOT NULL` column with a default, shaped like a catalog (Docker) build.
fn catalog_column(name: &str, data_type: &str, default: &str) -> Column {
    Column {
        nullable: false,
        default: Some(default.into()),
        ..Column::new(name, data_type)
    }
}

/// MySQL's `information_schema.COLUMNS.COLUMN_DEFAULT` reports string literals
/// without quotes (`draft` for `DEFAULT 'draft'`, empty for `DEFAULT ''`) and
/// expression defaults without their parentheses (`uuid()`); the export must
/// still write executable MySQL.
#[test]
fn mysql_catalog_defaults_are_written_as_literals_or_expressions() {
    let mut m = SchemaModel::new();
    let mut t = Table::new(QualifiedName::unqualified("docs"));
    for (name, ty, default) in [
        ("status", "varchar(20)", "draft"),
        ("empty", "varchar(20)", ""),
        ("quote", "varchar(20)", r"it's a \ b"),
        ("code", "varchar(10)", "007"),
        ("kind", "enum('x','y')", "y"),
        ("at", "datetime", "2020-01-01 00:00:00"),
        ("n", "int", "0"),
        ("neg", "int", "-1"),
        ("price", "decimal(5,2)", "1.50"),
        ("created", "datetime", "CURRENT_TIMESTAMP"),
        ("precise", "timestamp(3)", "CURRENT_TIMESTAMP(3)"),
        ("uid", "char(36)", "uuid()"),
        ("today", "date", "curdate()"),
        ("sum", "int", "(1 + 2)"),
        ("flag", "bit(1)", "b'1'"),
        ("bytes", "binary(2)", "0x4142"),
        ("lit", "varchar(20)", r"_utf8mb4\'lit\'"),
        ("parsed", "varchar(20)", "'already quoted'"),
        ("nul", "varchar(20)", "NULL"),
    ] {
        t.columns.push(Column {
            // `NOT NULL DEFAULT NULL` is not valid MySQL.
            nullable: name == "nul",
            ..catalog_column(name, ty, default)
        });
    }
    m.insert_table(t);
    for dialect in [Dialect::MySql, Dialect::MariaDb] {
        let sql = export_sql(&m, dialect);
        for expected in [
            "`status` varchar(20) NOT NULL DEFAULT 'draft',",
            "`empty` varchar(20) NOT NULL DEFAULT '',",
            r"`quote` varchar(20) NOT NULL DEFAULT 'it''s a \\ b',",
            "`code` varchar(10) NOT NULL DEFAULT '007',",
            "`kind` enum('x','y') NOT NULL DEFAULT 'y',",
            "`at` datetime NOT NULL DEFAULT '2020-01-01 00:00:00',",
            "`n` int NOT NULL DEFAULT 0,",
            "`neg` int NOT NULL DEFAULT -1,",
            "`price` decimal(5,2) NOT NULL DEFAULT 1.50,",
            "`created` datetime NOT NULL DEFAULT CURRENT_TIMESTAMP,",
            "`precise` timestamp(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3),",
            "`uid` char(36) NOT NULL DEFAULT (uuid()),",
            "`today` date NOT NULL DEFAULT (curdate()),",
            "`sum` int NOT NULL DEFAULT (1 + 2),",
            "`flag` bit(1) NOT NULL DEFAULT b'1',",
            "`bytes` binary(2) NOT NULL DEFAULT 0x4142,",
            "`parsed` varchar(20) NOT NULL DEFAULT 'already quoted',",
            "`nul` varchar(20) DEFAULT NULL",
        ] {
            assert!(
                sql.contains(expected),
                "{dialect}: missing {expected}\n{sql}"
            );
        }
        assert!(!sql.contains("DEFAULT ,"), "{dialect}: {sql}");
    }
    // MySQL prints string literals inside expression defaults with `\'`.
    let sql = export_sql(&m, Dialect::MySql);
    assert!(
        sql.contains("`lit` varchar(20) NOT NULL DEFAULT (_utf8mb4'lit'),"),
        "{sql}"
    );
}

/// A PostgreSQL catalog build reports `serial` columns as `integer` with
/// `nextval('<table>_<column>_seq'::regclass)` and does not list the owned
/// sequence; the export must not reference a sequence it never creates.
#[test]
fn postgresql_catalog_serials_and_sequences_are_created() {
    let mut m = SchemaModel::new();
    let pk = |c: &str| PrimaryKey {
        name: None,
        columns: vec![c.into()],
    };
    let mut shipments = Table::new(QualifiedName::new("public", "shipments"));
    shipments.columns.push(catalog_column(
        "id",
        "integer",
        "nextval('shipments_id_seq'::regclass)",
    ));
    shipments.primary_key = Some(pk("id"));
    let mut orders = Table::new(QualifiedName::new("sales", "Orders"));
    orders.columns.push(catalog_column(
        "id",
        "bigint",
        "nextval('sales.\"Orders_id_seq\"'::regclass)",
    ));
    orders.columns.push(catalog_column(
        "n",
        "smallint",
        "nextval('sales.\"Orders_n_seq\"'::regclass)",
    ));
    // Not the implicit serial name, and nullable: keep the default and create
    // the sequence.
    let mut legacy = Table::new(QualifiedName::new("public", "legacy"));
    legacy.columns.push(Column {
        nullable: true,
        ..catalog_column("id", "integer", "nextval('legacy_seq'::regclass)")
    });
    legacy.columns.push(catalog_column(
        "ref",
        "bigint",
        "nextval('sales.\"Shared Seq\"'::regclass)",
    ));
    m.insert_table(shipments);
    m.insert_table(orders);
    m.insert_table(legacy);
    m.schemas.insert("sales".into());

    let sql = export_sql(&m, Dialect::PostgreSql);
    assert!(sql.contains("\"id\" serial NOT NULL"), "{sql}");
    assert!(sql.contains("\"id\" bigserial NOT NULL"), "{sql}");
    assert!(sql.contains("\"n\" smallserial NOT NULL"), "{sql}");
    assert!(!sql.contains("shipments_id_seq"), "{sql}");
    assert!(!sql.contains("Orders_id_seq"), "{sql}");
    assert!(
        sql.contains("CREATE SEQUENCE IF NOT EXISTS \"legacy_seq\";"),
        "{sql}"
    );
    assert!(
        sql.contains("CREATE SEQUENCE IF NOT EXISTS \"sales\".\"Shared Seq\";"),
        "{sql}"
    );
    assert!(
        pos(&sql, "CREATE SCHEMA IF NOT EXISTS \"sales\"")
            < pos(&sql, "CREATE SEQUENCE IF NOT EXISTS \"sales\"")
    );
    assert!(pos(&sql, "CREATE SEQUENCE") < pos(&sql, "CREATE TABLE"));
    assert!(
        sql.contains("\"id\" integer DEFAULT nextval('legacy_seq'::regclass),"),
        "{sql}"
    );
    // Re-parses cleanly.
    let back = parse_ddl(&sql, Dialect::PostgreSql);
    assert!(back.warnings.is_empty(), "{:#?}\n{sql}", back.warnings);
}

/// pg_dump-shaped input: the sequence is created explicitly, so the column keeps
/// its `nextval` default (no serial), the sequence is re-created and the model
/// round-trips.
#[test]
fn postgresql_explicit_sequences_round_trip() {
    let sql = "CREATE SEQUENCE public.t_id_seq;\nCREATE TABLE public.t (id integer NOT NULL DEFAULT nextval('public.t_id_seq'::regclass), PRIMARY KEY (id));";
    let model = parse_ddl(sql, Dialect::PostgreSql).schema;
    let out = assert_round_trip(&model, Dialect::PostgreSql);
    assert!(
        out.contains("CREATE SEQUENCE IF NOT EXISTS \"public\".\"t_id_seq\";"),
        "{out}"
    );
    assert!(!out.contains("serial"), "{out}");
}
