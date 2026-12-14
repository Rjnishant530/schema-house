//! Shared fixtures for the sh-model integration tests.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};

use sh_model::{
    Area, BuiltFrom, CheckConstraint, Column, CompositeField, CompositeType, DiagramDoc, Dialect,
    EnumType, FkAction, ForeignKey, Identity, Index, Note, PrimaryKey, Provenance, QualifiedName,
    SchemaLayout, SchemaModel, Snapshot, SourceKind, Suppression, SuppressionKey, Table, TableKind,
    TableLayout, UniqueConstraint, UnrepresentedObject, Viewpoint, ViewpointTable,
};

pub fn qn(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

/// `public.<name>` with one `text` column per name in `cols`.
pub fn table(name: &str, cols: &[&str]) -> Table {
    let mut t = Table::new(qn("public", name));
    t.columns = cols.iter().map(|c| Column::new(*c, "text")).collect();
    t
}

/// A schema holding `tables`.
pub fn model(tables: Vec<Table>) -> SchemaModel {
    let mut m = SchemaModel::new();
    for t in tables {
        m.insert_table(t);
    }
    m
}

/// A document exercising every field.
pub fn sample_doc() -> DiagramDoc {
    let mut doc = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    doc.source.image = Some("postgres:17@sha256:0123abcd".into());
    doc.schemas
        .insert("audit".into(), SchemaLayout { hidden: true });
    doc.schemas
        .insert("public".into(), SchemaLayout { hidden: false });

    doc.tables.insert(
        qn("public", "accounts"),
        TableLayout {
            x: 120,
            y: 40,
            collapsed: false,
            color: Some("#4f7".into()),
            hidden: false,
            area: Some("billing".into()),
            note: Some("Owns invoices".into()),
            suppress: BTreeMap::new(),
        },
    );
    doc.tables.insert(
        qn("public", "orders"),
        TableLayout {
            x: 480,
            y: -40,
            collapsed: true,
            color: Some("#112233".into()),
            hidden: false,
            area: Some("billing".into()),
            note: None,
            suppress: BTreeMap::new(),
        },
    );
    doc.tables
        .insert(qn("public", "Users"), TableLayout::at(10, 600));
    doc.tables
        .insert(qn("public", "users"), TableLayout::at(400, 600));
    doc.tables.insert(
        qn("public", "a.b"),
        TableLayout {
            hidden: true,
            ..TableLayout::at(-300, 0)
        },
    );
    doc.tables
        .insert(qn("audit", "log"), TableLayout::at(900, 900));

    doc.areas.insert(
        "billing".into(),
        Area {
            x: 100,
            y: 0,
            w: 800,
            h: 400,
            label: "Billing \"core\"".into(),
            color: Some("#ffcc0080".into()),
        },
    );
    doc.notes.insert(
        "n1".into(),
        Note {
            x: 50,
            y: 450,
            w: 240,
            h: 120,
            color: None,
            tables: BTreeSet::from([qn("public", "orders"), qn("public", "accounts")]),
            text: "# Orders\n\nTitle\n=======\nPaid orders are \"final\".\\n\n\ttabbed line\n"
                .into(),
        },
    );
    doc.notes.insert(
        "n2".into(),
        Note {
            x: 0,
            y: 0,
            w: 100,
            h: 50,
            color: Some("#abc".into()),
            tables: BTreeSet::new(),
            text: "one line".into(),
        },
    );
    doc
}

/// A suppression with `reason`.
pub fn because(reason: &str) -> Suppression {
    Suppression {
        reason: reason.into(),
    }
}

/// [`sample_doc`] plus lint settings: two rule switches (one an id no
/// rule has) and four suppressions on two tables, covering every object
/// kind, an empty and a multi-line reason, a column name with a comma and
/// an unknown rule id.
pub fn lint_doc() -> DiagramDoc {
    let mut doc = sample_doc();
    doc.lint.disabled_rules = BTreeSet::from(["isolated-table".into(), "future-rule".into()]);
    let accounts = doc.tables.get_mut(&qn("public", "accounts")).unwrap();
    accounts.suppress.insert(
        SuppressionKey::table("no-primary-key"),
        because("Append-only log.\n=======\nSee ADR 7."),
    );
    accounts.suppress.insert(
        SuppressionKey::columns("fk-without-index", ["tenant,id", "user_id"]),
        because(""),
    );
    let orders = doc.tables.get_mut(&qn("public", "orders")).unwrap();
    orders.suppress.insert(
        SuppressionKey::index("redundant-index", "idx_orders_user"),
        because("Kept for the \"planner\"."),
    );
    orders
        .suppress
        .insert(SuppressionKey::table("future-rule"), because(""));
    doc
}

/// `(schema, name, x, y)` members as a viewpoint's table map.
pub fn members(list: &[(&str, &str, i32, i32)]) -> BTreeMap<QualifiedName, ViewpointTable> {
    list.iter()
        .map(|&(s, n, x, y)| (qn(s, n), ViewpointTable::at(x, y)))
        .collect()
}

/// [`sample_doc`] plus three viewpoints: one with a quoted name and
/// members in a schemaless (`""`) and a dotted table name, one with a
/// single member, and an empty one.
pub fn viewpoint_doc() -> DiagramDoc {
    let mut doc = sample_doc();
    doc.viewpoints.insert(
        "billing-3f9a".into(),
        Viewpoint {
            name: "Billing \"core\"".into(),
            tables: members(&[
                ("public", "accounts", 120, 40),
                ("public", "orders", 480, -40),
                ("", "orders", 0, 300),
                ("public", "a.b", -300, 0),
            ]),
        },
    );
    doc.viewpoints.insert(
        "auth-0001".into(),
        Viewpoint {
            name: "Auth".into(),
            tables: members(&[("public", "users", 10, 20)]),
        },
    );
    doc.viewpoints.insert(
        "empty-ffff".into(),
        Viewpoint {
            name: "Empty".into(),
            tables: BTreeMap::new(),
        },
    );
    doc
}

/// A snapshot exercising every schema-model feature.
pub fn sample_snapshot() -> Snapshot {
    let mut schema = SchemaModel::new();

    let mut accounts = Table::new(qn("public", "accounts"));
    accounts.comment = Some("Customer accounts\nsecond line".into());
    accounts.columns = vec![
        Column {
            identity: Some(Identity::Always),
            nullable: false,
            ..Column::new("id", "bigint")
        },
        Column {
            nullable: false,
            comment: Some("login \"email\"".into()),
            ..Column::new("email", "character varying(255)")
        },
        Column {
            default: Some("now()".into()),
            ..Column::new("created_at", "timestamp with time zone")
        },
        Column {
            generated: Some("lower(email)".into()),
            ..Column::new("email_lower", "text")
        },
        Column::new("status", "account_status"),
    ];
    accounts.primary_key = Some(PrimaryKey {
        name: Some("accounts_pkey".into()),
        columns: vec!["id".into()],
    });
    accounts.unique_constraints = vec![UniqueConstraint {
        name: Some("accounts_email_key".into()),
        columns: vec!["email".into()],
    }];
    accounts.check_constraints = vec![
        CheckConstraint {
            name: Some("email_has_at".into()),
            expression: "(email ~~ '%@%'::text)".into(),
        },
        CheckConstraint {
            name: None,
            expression: "(id > 0)".into(),
        },
    ];
    accounts.indexes = vec![
        Index {
            name: "accounts_pkey".into(),
            columns: vec!["id".into()],
            unique: true,
            method: Some("btree".into()),
            predicate: None,
        },
        Index {
            name: "accounts_active_email".into(),
            columns: vec!["lower(email)".into()],
            unique: false,
            method: Some("btree".into()),
            predicate: Some("(status = 'active'::account_status)".into()),
        },
    ];
    schema.insert_table(accounts);

    let mut lines = Table::new(qn("public", "order_lines"));
    lines.columns = vec![
        Column {
            nullable: false,
            ..Column::new("order_id", "bigint")
        },
        Column {
            nullable: false,
            ..Column::new("account_id", "bigint")
        },
        Column {
            nullable: false,
            ..Column::new("line_no", "integer")
        },
    ];
    lines.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["order_id".into(), "line_no".into()],
    });
    lines.foreign_keys = vec![
        ForeignKey {
            name: Some("lines_order_fk".into()),
            columns: vec!["order_id".into(), "account_id".into()],
            referenced_table: qn("public", "orders"),
            referenced_columns: vec!["id".into(), "account_id".into()],
            on_delete: FkAction::Cascade,
            on_update: FkAction::NoAction,
        },
        ForeignKey {
            name: None,
            columns: vec!["account_id".into()],
            referenced_table: qn("public", "accounts"),
            referenced_columns: vec!["id".into()],
            on_delete: FkAction::SetNull,
            on_update: FkAction::Restrict,
        },
    ];
    schema.insert_table(lines);

    let mut users_upper = Table::new(qn("public", "Users"));
    users_upper.columns = vec![Column::new("id", "integer")];
    schema.insert_table(users_upper);
    let mut users = Table::new(qn("public", "users"));
    users.columns = vec![Column::new("id", "integer")];
    schema.insert_table(users);
    let mut dotted = Table::new(qn("public", "a.b"));
    dotted.columns = vec![Column::new("x", "text")];
    schema.insert_table(dotted);

    let mut view = Table::new(qn("public", "active_accounts"));
    view.kind = TableKind::View;
    view.columns = vec![Column::new("id", "bigint")];
    view.view_definition = Some(" SELECT accounts.id\n   FROM accounts;".into());
    schema.insert_table(view);

    schema.insert_enum(EnumType {
        name: qn("public", "account_status"),
        values: vec!["pending".into(), "active".into(), "closed".into()],
    });
    schema.insert_composite(CompositeType {
        name: qn("public", "money_amount"),
        fields: vec![
            CompositeField {
                name: "amount".into(),
                data_type: "numeric(12,2)".into(),
            },
            CompositeField {
                name: "currency".into(),
                data_type: "character(3)".into(),
            },
        ],
    });
    schema.unrepresented = vec![
        UnrepresentedObject {
            kind: "trigger".into(),
            schema: "public".into(),
            name: "accounts_touch".into(),
            table: Some(qn("public", "accounts")),
            detail: Some("BEFORE UPDATE".into()),
        },
        UnrepresentedObject {
            kind: "function".into(),
            schema: "public".into(),
            name: "touch()".into(),
            table: None,
            detail: None,
        },
    ];

    Snapshot {
        provenance: Provenance {
            executed: true,
            source: SourceKind::Database,
            dialect: Dialect::PostgreSql,
            image_digest: Some("sha256:0123abcd".into()),
            introspector_version: "postgresql/1".into(),
            context_fingerprint: None,
        },
        built_from: vec![
            BuiltFrom {
                unit_id: "20240101000000".into(),
                fingerprint: sh_model::fingerprint("create table accounts();\n"),
            },
            BuiltFrom {
                unit_id: "20240102000000".into(),
                fingerprint: sh_model::fingerprint("create table orders();\n"),
            },
        ],
        schema,
    }
}

pub fn golden_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(name)
}

/// Compares `actual` with a golden file. With `SH_UPDATE_GOLDEN=1` the
/// golden is (re)written instead.
pub fn assert_golden(name: &str, actual: &str) {
    let path = golden_path(name);
    if std::env::var_os("SH_UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected =
        std::fs::read(&path).unwrap_or_else(|e| panic!("missing golden {}: {e}", path.display()));
    assert!(
        expected == actual.as_bytes(),
        "golden {name} differs.\n--- expected ---\n{}\n--- actual ---\n{actual}",
        String::from_utf8_lossy(&expected)
    );
}
