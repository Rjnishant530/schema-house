//! DBML export (U2): golden output, determinism, round trips through
//! `parse`, and the documented lossy cases.

use std::path::PathBuf;

use sh_dbml::mapping::{INDEX_TYPES, IndexPart, default_index_name, increment_identity};
use sh_dbml::{emit, parse};
use sh_ddl::parse_ddl;
use sh_model::{
    Area, CheckConstraint, Column, CompositeField, CompositeType, DiagramDoc, Dialect, EnumType,
    FkAction, ForeignKey, Identity, Index, PrimaryKey, QualifiedName, SchemaModel, Table,
    TableKind, TableLayout, UniqueConstraint, UnrepresentedObject,
};

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn repo_fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(path)
}

/// Compares `actual` with `golden/<file>`; `UPDATE_GOLDEN=1` rewrites it.
fn check_golden(file: &str, actual: &str) {
    let path = golden_dir().join(file);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, actual).expect("write golden");
    }
    let expected = std::fs::read_to_string(&path)
        .expect("golden file (run with UPDATE_GOLDEN=1 to create)")
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "golden mismatch for {file}");
}

fn q(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

/// `m` with everything DBML cannot carry removed or normalized (KTD3):
/// views, composite types, unrepresented objects, generated expressions,
/// index predicates and non-btree/hash methods, single-column unique
/// constraint names and empty schemas are dropped; identities become the
/// dialect's natural one (so `Always` becomes `ByDefault`); composite
/// unique constraints become unique indexes.
fn representable(m: &SchemaModel, dialect: Dialect) -> SchemaModel {
    let mut out = SchemaModel::new();
    for t in m.tables.values().filter(|t| !t.is_view()) {
        let mut t = t.clone();
        for c in &mut t.columns {
            c.generated = None;
            c.identity = c.identity.map(|_| increment_identity(dialect));
        }
        let mut uniques = Vec::new();
        for u in std::mem::take(&mut t.unique_constraints) {
            if u.columns.len() == 1 {
                uniques.push(UniqueConstraint {
                    name: None,
                    columns: u.columns,
                });
            } else {
                let parts: Vec<IndexPart<'_>> =
                    u.columns.iter().map(|c| IndexPart::Column(c)).collect();
                let name = u
                    .name
                    .clone()
                    .unwrap_or_else(|| default_index_name(&t.name.name, &parts));
                t.indexes.push(Index {
                    name,
                    columns: u.columns.clone(),
                    unique: true,
                    method: None,
                    predicate: None,
                });
            }
        }
        t.unique_constraints = uniques;
        for i in &mut t.indexes {
            i.predicate = None;
            if i.method
                .as_deref()
                .is_some_and(|m| !INDEX_TYPES.contains(&m))
            {
                i.method = None;
            }
        }
        out.insert_table(t);
    }
    let names: Vec<QualifiedName> = out.tables.keys().cloned().collect();
    for t in out.tables.values_mut() {
        t.foreign_keys
            .retain(|fk| names.contains(&fk.referenced_table));
    }
    out.enums = m.enums.clone();
    out.normalize();
    out
}

/// `parse(emit(m)) == m` with no warnings, diffing per table on failure.
fn assert_round_trip(model: &SchemaModel, dialect: Dialect, layout: Option<&DiagramDoc>) -> String {
    let dbml = emit(model, dialect, layout, Some("rt"));
    let back = parse(&dbml, dialect);
    assert!(
        back.warnings.is_empty(),
        "re-parse warnings: {:#?}\n{dbml}",
        back.warnings
    );
    if back.schema != *model {
        for (name, t) in &model.tables {
            assert_eq!(
                back.schema.tables.get(name),
                Some(t),
                "table {name}\n{dbml}"
            );
        }
        assert_eq!(back.schema, *model, "{dbml}");
    }
    dbml
}

/// Reads every `.sql` file of `dir` in name order and parses it with sh-ddl.
fn sql_dir_model(dir: &str, dialect: Dialect) -> SchemaModel {
    let path = repo_fixture(dir);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "sql"))
        .collect();
    files.sort();
    let sql: String = files
        .iter()
        .map(|f| std::fs::read_to_string(f).expect("sql") + "\n")
        .collect();
    let r = parse_ddl(&sql, dialect);
    assert!(r.warnings.is_empty(), "{dir}: {:#?}", r.warnings);
    r.schema
}

fn sql_file_model(file: &str, dialect: Dialect) -> SchemaModel {
    let sql = std::fs::read_to_string(golden_dir().join(file)).expect("sql");
    let r = parse_ddl(&sql, dialect);
    assert!(r.warnings.is_empty(), "{file}: {:#?}", r.warnings);
    r.schema
}

fn col(name: &str, ty: &str) -> Column {
    Column::new(name, ty)
}

/// A PostgreSQL schema touching every KTD3 row.
fn full_schema() -> SchemaModel {
    let mut m = SchemaModel::new();
    m.schemas.insert("archive".into());

    let mut users = Table::new(q("public", "users"));
    users.comment = Some("People who sign in".into());
    users.columns = vec![
        Column {
            nullable: false,
            identity: Some(Identity::ByDefault),
            ..col("id", "bigint")
        },
        Column {
            nullable: false,
            comment: Some("Login; it's unique\nper tenant".into()),
            ..col("email", "varchar(255)")
        },
        col("Display Name", "character varying"),
        Column {
            default: Some("'happy'".into()),
            ..col("status", "mood")
        },
        Column {
            nullable: false,
            default: Some("now()".into()),
            ..col("created_at", "timestamptz")
        },
        Column {
            default: Some("0".into()),
            ..col("score", "numeric(10,2)")
        },
        Column {
            default: Some("true".into()),
            ..col("active", "boolean")
        },
        Column {
            generated: Some("score * 2".into()),
            ..col("score_x2", "numeric")
        },
        col("tags", "text[]"),
    ];
    users.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["id".into()],
    });
    users.unique_constraints = vec![UniqueConstraint {
        name: None,
        columns: vec!["email".into()],
    }];
    users.check_constraints = vec![CheckConstraint {
        name: None,
        expression: "score >= 0".into(),
    }];
    users.indexes = vec![
        Index {
            name: "users_lower_email".into(),
            columns: vec!["lower(email)".into()],
            unique: true,
            method: None,
            predicate: None,
        },
        Index {
            name: "users_created_idx".into(),
            columns: vec!["created_at DESC".into(), "status".into()],
            unique: false,
            method: Some("btree".into()),
            predicate: None,
        },
        Index {
            name: "users_tags_idx".into(),
            columns: vec!["tags".into()],
            unique: false,
            method: Some("gin".into()),
            predicate: Some("active".into()),
        },
    ];
    m.insert_table(users);

    let mut orders = Table::new(q("public", "orders"));
    orders.columns = vec![
        Column {
            nullable: false,
            identity: Some(Identity::Always),
            ..col("id", "int")
        },
        Column {
            nullable: false,
            ..col("user_id", "bigint")
        },
        Column {
            nullable: false,
            default: Some("0".into()),
            ..col("total", "numeric(12,2)")
        },
    ];
    orders.primary_key = Some(PrimaryKey {
        name: Some("orders_pkey".into()),
        columns: vec!["id".into()],
    });
    orders.foreign_keys = vec![ForeignKey {
        name: Some("orders_user_fk".into()),
        columns: vec!["user_id".into()],
        referenced_table: q("public", "users"),
        referenced_columns: vec!["id".into()],
        on_delete: FkAction::Cascade,
        on_update: FkAction::Restrict,
    }];
    orders.check_constraints = vec![CheckConstraint {
        name: Some("orders_total_positive".into()),
        expression: "total >= 0".into(),
    }];
    m.insert_table(orders);

    let mut lines = Table::new(q("billing", "invoice_lines"));
    lines.comment = Some("Invoice lines".into());
    lines.columns = vec![
        Column {
            nullable: false,
            ..col("order_id", "int")
        },
        Column {
            nullable: false,
            ..col("line_no", "int")
        },
        col("sku", "INT UNSIGNED"),
        col("amount", "double precision"),
    ];
    lines.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["order_id".into(), "line_no".into()],
    });
    lines.unique_constraints = vec![
        UniqueConstraint {
            name: None,
            columns: vec!["order_id".into(), "sku".into()],
        },
        UniqueConstraint {
            name: Some("lines_sku_key".into()),
            columns: vec!["sku".into()],
        },
    ];
    lines.foreign_keys = vec![
        ForeignKey {
            name: None,
            columns: vec!["order_id".into()],
            referenced_table: q("public", "orders"),
            referenced_columns: vec!["id".into()],
            on_delete: FkAction::SetNull,
            on_update: FkAction::NoAction,
        },
        ForeignKey {
            name: None,
            columns: vec!["sku".into()],
            referenced_table: q("public", "products"),
            referenced_columns: vec!["id".into()],
            on_delete: FkAction::NoAction,
            on_update: FkAction::NoAction,
        },
    ];
    m.insert_table(lines);

    let mut view = Table::new(q("public", "big_orders"));
    view.kind = TableKind::View;
    view.columns = vec![col("id", "int")];
    view.view_definition = Some("SELECT id\nFROM orders\nWHERE total > 1000".into());
    m.insert_table(view);

    m.insert_enum(EnumType {
        name: q("public", "mood"),
        values: vec!["happy".into(), "it's ok".into()],
    });
    m.insert_enum(EnumType {
        name: q("billing", "currency"),
        values: vec!["eur".into(), "usd".into()],
    });
    m.insert_composite(CompositeType {
        name: q("public", "address"),
        fields: vec![
            CompositeField {
                name: "street".into(),
                data_type: "text".into(),
            },
            CompositeField {
                name: "zip".into(),
                data_type: "varchar(10)".into(),
            },
        ],
    });
    m.unrepresented.push(UnrepresentedObject {
        kind: "trigger".into(),
        schema: "public".into(),
        name: "touch".into(),
        table: Some(q("public", "users")),
        detail: Some("BEFORE UPDATE".into()),
    });
    m.normalize();
    m
}

fn full_layout() -> DiagramDoc {
    let mut doc = DiagramDoc::new("ddl", Some(Dialect::PostgreSql));
    doc.tables.insert(
        q("public", "users"),
        TableLayout {
            color: Some("#3498db".into()),
            note: Some("Check with legal\nbefore changes".into()),
            area: Some("core".into()),
            ..TableLayout::at(0, 0)
        },
    );
    doc.tables.insert(
        q("public", "orders"),
        TableLayout {
            note: Some("Hot table".into()),
            area: Some("core".into()),
            ..TableLayout::at(300, 0)
        },
    );
    doc.tables.insert(
        q("billing", "invoice_lines"),
        TableLayout {
            color: Some("#abc".into()),
            area: Some("billing".into()),
            ..TableLayout::at(0, 300)
        },
    );
    doc.areas.insert(
        "core".into(),
        Area {
            label: "Core".into(),
            color: Some("#ff0000".into()),
            ..Area::default()
        },
    );
    doc.areas.insert(
        "billing".into(),
        Area {
            label: "Billing & Money".into(),
            ..Area::default()
        },
    );
    doc.areas.insert(
        "empty".into(),
        Area {
            label: "Nothing here".into(),
            ..Area::default()
        },
    );
    doc
}

#[test]
fn golden_output_without_layout() {
    let dbml = emit(&full_schema(), Dialect::PostgreSql, None, Some("shop"));
    check_golden("full.dbml", &dbml);
    assert!(!dbml.contains("headercolor"));
    assert!(!dbml.contains("TableGroup"));
}

#[test]
fn golden_output_with_layout() {
    let dbml = emit(
        &full_schema(),
        Dialect::PostgreSql,
        Some(&full_layout()),
        Some("shop"),
    );
    check_golden("full_layout.dbml", &dbml);
}

#[test]
fn full_schema_round_trips_after_removing_unrepresentable_features() {
    let m = full_schema();
    let dbml = emit(&m, Dialect::PostgreSql, None, None);
    let back = parse(&dbml, Dialect::PostgreSql);
    assert!(back.warnings.is_empty(), "{:#?}\n{dbml}", back.warnings);
    let expected = representable(&m, Dialect::PostgreSql);
    for (name, t) in &expected.tables {
        assert_eq!(
            back.schema.tables.get(name),
            Some(t),
            "table {name}\n{dbml}"
        );
    }
    assert_eq!(back.schema, expected, "{dbml}");
    assert_round_trip(&expected, Dialect::PostgreSql, None);
}

#[test]
fn layout_comes_back_as_hints() {
    let dbml = emit(
        &full_schema(),
        Dialect::PostgreSql,
        Some(&full_layout()),
        None,
    );
    let back = parse(&dbml, Dialect::PostgreSql);
    assert!(back.warnings.is_empty(), "{:#?}", back.warnings);
    assert_eq!(back.hints.table_colors[&q("public", "users")], "#3498db");
    assert_eq!(
        back.hints.table_colors[&q("billing", "invoice_lines")],
        "#abc"
    );
    let groups: Vec<(&str, Option<&str>, usize)> = back
        .hints
        .groups
        .iter()
        .map(|g| (g.name.as_str(), g.color.as_deref(), g.tables.len()))
        .collect();
    assert_eq!(
        groups,
        [("Billing & Money", None, 1), ("Core", Some("#ff0000"), 2)]
    );
    // A table with no comment but a layout note exports the note.
    assert_eq!(
        back.schema.tables[&q("public", "orders")]
            .comment
            .as_deref(),
        Some("Hot table")
    );
}

#[test]
fn comment_and_layout_note_emit_note_and_comment_line() {
    let dbml = emit(
        &full_schema(),
        Dialect::PostgreSql,
        Some(&full_layout()),
        None,
    );
    let expected =
        "  // note: Check with legal\n  // note: before changes\n  Note: 'People who sign in'\n";
    assert!(dbml.contains(expected), "{dbml}");
    let back = parse(&dbml, Dialect::PostgreSql);
    assert_eq!(
        back.schema.tables[&q("public", "users")].comment.as_deref(),
        Some("People who sign in")
    );
}

#[test]
fn plain_sql_fixtures_round_trip() {
    for (dir, dialect) in [
        ("plain-sql/postgres", Dialect::PostgreSql),
        ("plain-sql/mysql", Dialect::MySql),
        ("plain-sql/mysql", Dialect::MariaDb),
        ("plain-sql/sqlite", Dialect::Sqlite),
        ("plain-sql/ansi", Dialect::PostgreSql),
        ("plain-sql/ansi", Dialect::SqlServer),
        ("plain-sql/repo-root/db/migrations", Dialect::PostgreSql),
        ("plain-sql/natural-sort", Dialect::PostgreSql),
    ] {
        let m = representable(&sql_dir_model(dir, dialect), dialect);
        assert!(!m.tables.is_empty(), "{dir}");
        assert_round_trip(&m, dialect, None);
    }
}

#[test]
fn rich_sql_inputs_round_trip() {
    for (file, dialect) in [
        ("roundtrip_postgresql.sql", Dialect::PostgreSql),
        ("roundtrip_mysql.sql", Dialect::MySql),
        ("roundtrip_sqlite.sql", Dialect::Sqlite),
    ] {
        let source = sql_file_model(file, dialect);
        let m = representable(&source, dialect);
        assert!(m.tables.len() >= 3, "{file}");
        assert_round_trip(&m, dialect, None);
        // The unreduced model emits without warnings on re-parse too.
        let back = parse(&emit(&source, dialect, None, None), dialect);
        assert!(back.warnings.is_empty(), "{file}: {:#?}", back.warnings);
        assert_eq!(back.schema, m, "{file}");
    }
}

#[test]
fn emit_is_deterministic_with_lf_and_trailing_newline() {
    let m = full_schema();
    let layout = full_layout();
    let a = emit(&m, Dialect::PostgreSql, Some(&layout), Some("p"));
    let b = emit(
        &m.clone(),
        Dialect::PostgreSql,
        Some(&layout.clone()),
        Some("p"),
    );
    assert_eq!(a, b);
    assert!(a.ends_with("}\n") || a.ends_with('\n'));
    assert!(!a.ends_with("\n\n"));
    assert!(!a.contains('\r'));
    // Insertion order of the source does not matter.
    let mut shuffled = m.clone();
    for t in shuffled.tables.values_mut() {
        t.foreign_keys.reverse();
        t.indexes.reverse();
        t.check_constraints.reverse();
    }
    assert_eq!(
        emit(&shuffled, Dialect::PostgreSql, Some(&layout), Some("p")),
        a
    );
}

#[test]
fn unrepresentable_objects_become_comments_and_parse_back_to_nothing() {
    let m = full_schema();
    let dbml = emit(&m, Dialect::PostgreSql, None, None);
    for needle in [
        "// Not representable in DBML:",
        "// view big_orders",
        "//   SELECT id",
        "//   WHERE total > 1000",
        "// composite type address (street text, zip varchar(10))",
        "// trigger public.touch on users: BEFORE UPDATE",
        "// schema archive",
        "score_x2 numeric // generated: score * 2",
        "// index users_tags_idx: using gin; where active",
        "// Ref (target table or columns not in the diagram): billing.invoice_lines.sku > products.id",
        "unique] // unique constraint: lines_sku_key",
    ] {
        assert!(dbml.contains(needle), "missing `{needle}` in:\n{dbml}");
    }
    let back = parse(&dbml, Dialect::PostgreSql);
    assert!(back.warnings.is_empty(), "{:#?}", back.warnings);
    assert!(back.schema.composites.is_empty());
    assert!(back.schema.unrepresented.is_empty());
    assert!(!back.schema.tables.contains_key(&q("public", "big_orders")));
    assert!(back.schema.tables.values().all(|t| !t.is_view()));
    let users = &back.schema.tables[&q("public", "users")];
    assert_eq!(
        users.column("score_x2").and_then(|c| c.generated.clone()),
        None
    );
}

#[test]
fn awkward_identifiers_round_trip() {
    let mut m = SchemaModel::new();
    let mut t = Table::new(q("Weird Schema", "tâble \"quoted\" name"));
    t.comment = Some("back\\slash 'quote' `tick`".into());
    t.columns = vec![
        Column {
            nullable: false,
            ..col("id", "int")
        },
        Column {
            comment: Some("ünïcödé".into()),
            default: Some("'a''b\\c'".into()),
            ..col("naïve column", "text")
        },
        col("Note", "text"),
        col("indexes", "int"),
        col("with.dot", "int"),
        col("", "int"),
        Column {
            default: Some("lower('X`Y')".into()),
            ..col("table", "varchar(10)")
        },
    ];
    t.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["id".into()],
    });
    t.indexes = vec![Index {
        name: "idx \"x\"".into(),
        columns: vec!["naïve column".into(), "with.dot DESC".into()],
        unique: false,
        method: None,
        predicate: None,
    }];
    t.foreign_keys = vec![ForeignKey {
        name: Some("self fk".into()),
        columns: vec!["indexes".into()],
        referenced_table: t.name.clone(),
        referenced_columns: vec!["id".into()],
        on_delete: FkAction::NoAction,
        on_update: FkAction::SetDefault,
    }];
    m.insert_table(t);
    m.insert_enum(EnumType {
        name: q("Weird Schema", "ënum"),
        values: vec!["a b".into(), "\"q\"".into(), "x".into()],
    });
    m.normalize();
    assert_round_trip(&m, Dialect::PostgreSql, None);
}

#[test]
fn composite_unique_constraint_comes_back_as_a_unique_index() {
    let mut m = SchemaModel::new();
    let mut t = Table::new(q("public", "t"));
    t.columns = vec![col("a", "int"), col("b", "int")];
    t.unique_constraints = vec![
        UniqueConstraint {
            name: Some("t_a_b_key".into()),
            columns: vec!["a".into(), "b".into()],
        },
        UniqueConstraint {
            name: None,
            columns: vec!["b".into(), "a".into()],
        },
    ];
    m.insert_table(t);
    let back = parse(
        &emit(&m, Dialect::PostgreSql, None, None),
        Dialect::PostgreSql,
    );
    assert!(back.warnings.is_empty(), "{:#?}", back.warnings);
    let t = &back.schema.tables[&q("public", "t")];
    assert!(t.unique_constraints.is_empty(), "documented lossy case");
    assert_eq!(
        t.indexes,
        [
            Index {
                name: "t_a_b_key".into(),
                columns: vec!["a".into(), "b".into()],
                unique: true,
                method: None,
                predicate: None,
            },
            Index {
                name: "t_b_a_idx".into(),
                columns: vec!["b".into(), "a".into()],
                unique: true,
                method: None,
                predicate: None,
            },
        ]
    );
}

#[test]
fn identity_always_emits_increment_with_a_comment_and_comes_back_by_default() {
    let mut m = SchemaModel::new();
    let mut t = Table::new(q("public", "t"));
    t.columns = vec![Column {
        nullable: false,
        identity: Some(Identity::Always),
        ..col("id", "bigint")
    }];
    m.insert_table(t);
    let dbml = emit(&m, Dialect::PostgreSql, None, None);
    assert!(
        dbml.contains("  id bigint [not null, increment] // identity: always\n"),
        "{dbml}"
    );
    let back = parse(&dbml, Dialect::PostgreSql);
    assert_eq!(
        back.schema.tables[&q("public", "t")].columns[0].identity,
        Some(Identity::ByDefault),
        "documented lossy case"
    );
}

#[test]
fn schemaless_and_default_schema_names_are_unqualified() {
    let mut m = SchemaModel::new();
    let mut t = Table::new(q("dbo", "t"));
    t.columns = vec![col("a", "int")];
    m.insert_table(t);
    let mut t = Table::new(q("sales", "u"));
    t.columns = vec![col("a", "int")];
    m.insert_table(t);
    let dbml = emit(&m, Dialect::SqlServer, None, None);
    assert!(dbml.contains("Table t {"), "{dbml}");
    assert!(dbml.contains("Table sales.u {"), "{dbml}");
    assert!(dbml.contains("database_type: 'SQL Server'"), "{dbml}");
    assert_round_trip(&m, Dialect::SqlServer, None);

    let mut m = SchemaModel::new();
    let mut t = Table::new(q("", "t"));
    t.columns = vec![Column {
        identity: Some(Identity::AutoIncrement),
        nullable: false,
        ..col("id", "INT UNSIGNED")
    }];
    m.insert_table(t);
    let dbml = emit(&m, Dialect::MySql, None, None);
    assert!(
        dbml.contains("  id \"INT UNSIGNED\" [not null, increment]\n"),
        "{dbml}"
    );
    assert_round_trip(&m, Dialect::MySql, None);
}

#[test]
fn empty_model_emits_only_the_project() {
    let dbml = emit(&SchemaModel::new(), Dialect::Sqlite, None, None);
    assert_eq!(dbml, "Project {\n  database_type: 'SQLite'\n}\n");
    let back = parse(&dbml, Dialect::PostgreSql);
    assert!(back.warnings.is_empty());
    assert_eq!(back.project.database_type.as_deref(), Some("SQLite"));
}

#[test]
fn multi_line_and_escaped_text_round_trips() {
    let mut m = SchemaModel::new();
    let mut t = Table::new(q("public", "t"));
    t.comment = Some("first\n  indented\nit's \\ done".into());
    t.columns = vec![
        Column {
            comment: Some("\nstarts blank".into()),
            ..col("a", "int")
        },
        Column {
            comment: Some("tab\there".into()),
            default: Some("'multi\nline'".into()),
            ..col("b", "text")
        },
    ];
    t.check_constraints = vec![CheckConstraint {
        name: Some("multi".into()),
        expression: "a > 0\n  AND b <> '`'".into(),
    }];
    m.insert_table(t);
    assert_round_trip(&m, Dialect::PostgreSql, None);
}
