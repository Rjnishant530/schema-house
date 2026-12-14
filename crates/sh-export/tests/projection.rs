//! The viewer's visible-only projection (viewer/CLI plan, KTD11, R19, AE7):
//! hidden tables and everything that names them are gone before anything
//! is drawn or indexed.

use std::collections::BTreeSet;

use sh_export::viewer::{HIDDEN, HIDDEN_DEFINITION, Visible, project_visible};
use sh_export::{SvgOptions, export_svg};
use sh_model::{
    Area, Column, DiagramDoc, Dialect, ForeignKey, Index, Note, QualifiedName, SchemaLayout,
    SchemaModel, Table, TableKind, TableLayout, UnrepresentedObject, Viewpoint, ViewpointTable,
};

fn public(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn internal(name: &str) -> QualifiedName {
    QualifiedName::new("internal", name)
}

fn fk(column: &str, target: QualifiedName) -> ForeignKey {
    ForeignKey {
        name: Some(format!("fk_{column}")),
        columns: vec![column.into()],
        referenced_table: target,
        referenced_columns: vec!["id".into()],
        on_delete: Default::default(),
        on_update: Default::default(),
    }
}

fn table(name: QualifiedName, columns: &[&str]) -> Table {
    let mut t = Table::new(name);
    for c in columns {
        t.columns.push(Column::new(*c, "bigint"));
    }
    t
}

/// `public.orders` → `public.users` and → `internal.secrets`; the schema
/// `internal` (secrets, users, audit) is hidden; `public.legacy` is hidden
/// on its own; `public.report` is a view of visible tables.
fn case() -> (SchemaModel, DiagramDoc) {
    let mut s = SchemaModel::new();
    s.schemas = ["public".to_string(), "internal".to_string()].into();
    let mut orders = table(public("orders"), &["id", "user_id", "secret_id"]);
    orders.foreign_keys.push(fk("user_id", public("users")));
    orders
        .foreign_keys
        .push(fk("secret_id", internal("secrets")));
    orders.comment = Some("copied nightly into internal.secrets".into());
    orders.columns[2].comment = Some("points at Secrets (see internal.audit)".into());
    orders.indexes.push(Index {
        name: "orders_user".into(),
        columns: vec!["user_id".into()],
        unique: false,
        method: None,
        predicate: None,
    });
    s.insert_table(orders);
    let mut users = table(public("users"), &["id", "internal_note"]);
    users.comment = Some("mirrors internal.users nightly; users are people".into());
    s.insert_table(users);
    let mut secrets = table(internal("secrets"), &["id", "user_id"]);
    secrets.foreign_keys.push(fk("user_id", public("users")));
    s.insert_table(secrets);
    s.insert_table(table(internal("users"), &["id"]));
    s.insert_table(table(internal("audit"), &["id"]));
    s.insert_table(table(public("legacy"), &["id"]));
    let mut report = table(public("report"), &["id"]);
    report.kind = TableKind::View;
    report.view_definition = Some("SELECT internal_note FROM public.users".into());
    s.insert_table(report);
    let mut leak = table(public("leak"), &["id"]);
    leak.kind = TableKind::View;
    leak.view_definition = Some("SELECT s.id FROM INTERNAL.SECRETS s".into());
    s.insert_table(leak);
    s.unrepresented.push(UnrepresentedObject {
        kind: "trigger".into(),
        schema: "internal".into(),
        name: "secrets_audit".into(),
        table: Some(internal("secrets")),
        detail: None,
    });
    s.unrepresented.push(UnrepresentedObject {
        kind: "function".into(),
        schema: "public".into(),
        name: "touch".into(),
        table: None,
        detail: Some("touches legacy".into()),
    });

    let mut d = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    d.schemas
        .insert("internal".into(), SchemaLayout { hidden: true });
    for (i, q) in s.tables.keys().enumerate() {
        d.tables
            .insert(q.clone(), TableLayout::at(i as i32 * 300, 0));
    }
    d.tables.get_mut(&public("legacy")).unwrap().hidden = true;
    d.tables.get_mut(&public("orders")).unwrap().note = Some("legacy rows moved".into());
    d.areas.insert(
        "a".into(),
        Area {
            x: 0,
            y: 0,
            w: 900,
            h: 400,
            label: "secrets staging".into(),
            color: None,
        },
    );
    let note = |tables: &[QualifiedName], text: &str| Note {
        x: 0,
        y: 500,
        w: 200,
        h: 80,
        color: None,
        tables: tables.iter().cloned().collect(),
        text: text.into(),
    };
    d.notes.insert(
        "only_hidden".into(),
        note(&[internal("secrets")], "keep out"),
    );
    d.notes.insert(
        "mixed".into(),
        note(&[internal("audit"), public("orders")], "see audit"),
    );
    d.notes.insert("free".into(), note(&[], "a free note"));
    d.viewpoints.insert(
        "vp".into(),
        Viewpoint {
            name: "Secrets".into(),
            tables: [(internal("secrets"), ViewpointTable::at(0, 0))].into(),
        },
    );
    (s, d)
}

fn project() -> Visible {
    let (s, d) = case();
    project_visible(&s, &d)
}

#[test]
fn ae7_hidden_tables_and_their_foreign_keys_are_gone() {
    let v = project();
    let names: Vec<String> = v.schema.tables.keys().map(|q| q.to_string()).collect();
    assert_eq!(
        names,
        [
            "public.leak",
            "public.orders",
            "public.report",
            "public.users"
        ]
    );
    assert!(v.doc.tables.keys().all(|q| v.schema.tables.contains_key(q)));
    let orders = &v.schema.tables[&public("orders")];
    assert_eq!(orders.foreign_keys.len(), 1);
    assert_eq!(orders.foreign_keys[0].referenced_table, public("users"));
    assert_eq!(orders.indexes.len(), 1, "visible structure is kept");
    // The column that pointed only at the hidden table loses its FK flag.
    let geo = sh_geometry::DiagramGeometry::build(
        &v.schema,
        &v.doc,
        &sh_export::ResvgMetrics::new(),
        &Default::default(),
    );
    let t = geo
        .tables
        .iter()
        .find(|t| t.name == public("orders"))
        .unwrap();
    let flags: Vec<(&str, bool)> = t.rows.iter().map(|r| (r.name.as_str(), r.is_fk)).collect();
    assert_eq!(
        flags,
        [("id", false), ("user_id", true), ("secret_id", false)]
    );
    // Hidden schemas, their objects and viewpoints are not carried along.
    assert!(!v.schema.schemas.contains("internal"));
    assert!(!v.doc.schemas.contains_key("internal"));
    assert!(v.doc.viewpoints.is_empty());
    let objects: Vec<&str> = v
        .schema
        .unrepresented
        .iter()
        .map(|o| o.name.as_str())
        .collect();
    assert_eq!(objects, ["touch"]);
    assert_eq!(
        v.schema.unrepresented[0].detail.as_deref(),
        Some("touches [hidden]")
    );
}

#[test]
fn notes_only_on_hidden_tables_go_and_mixed_notes_keep_the_visible_ones() {
    let v = project();
    let ids: Vec<&str> = v.doc.notes.keys().map(String::as_str).collect();
    assert_eq!(ids, ["free", "mixed"]);
    assert_eq!(
        v.doc.notes["mixed"].tables,
        BTreeSet::from([public("orders")])
    );
    assert_eq!(v.doc.notes["mixed"].text, "see [hidden]");
}

#[test]
fn view_definitions_naming_hidden_tables_are_replaced() {
    let v = project();
    assert_eq!(
        v.schema.tables[&public("leak")].view_definition.as_deref(),
        Some(HIDDEN_DEFINITION)
    );
    assert_eq!(
        v.schema.tables[&public("report")]
            .view_definition
            .as_deref(),
        Some("SELECT internal_note FROM public.users"),
        "internal_note is not a hidden table's name"
    );
}

#[test]
fn a_view_naming_a_hidden_bare_name_is_matched_on_identifier_boundaries() {
    let mut s = SchemaModel::new();
    let mut v = table(public("v"), &["id"]);
    v.kind = TableKind::View;
    v.view_definition = Some("SELECT internal_note FROM visible_t".into());
    s.insert_table(v);
    s.insert_table(table(public("visible_t"), &["id", "internal_note"]));
    s.insert_table(table(public("internal"), &["id"]));
    let mut d = DiagramDoc::new("plain-sql", None);
    for q in s.tables.keys() {
        d.tables.insert(q.clone(), TableLayout::at(0, 0));
    }
    d.tables.get_mut(&public("internal")).unwrap().hidden = true;
    let p = project_visible(&s, &d);
    assert_eq!(
        p.schema.tables[&public("v")].view_definition.as_deref(),
        Some("SELECT internal_note FROM visible_t")
    );
    // The same name on its own is a match, in any case and quoting.
    for def in [
        "SELECT 1 FROM internal",
        "SELECT 1 FROM \"Internal\"",
        "SELECT 1 FROM public.INTERNAL",
        "SELECT 1 FROM `internal`",
    ] {
        s.tables.get_mut(&public("v")).unwrap().view_definition = Some(def.into());
        let p = project_visible(&s, &d);
        assert_eq!(
            p.schema.tables[&public("v")].view_definition.as_deref(),
            Some(HIDDEN_DEFINITION),
            "{def}"
        );
    }
}

#[test]
fn ae7_free_text_mentions_become_hidden() {
    let v = project();
    let orders = &v.schema.tables[&public("orders")];
    assert_eq!(
        orders.comment.as_deref(),
        Some("copied nightly into [hidden]")
    );
    assert_eq!(
        orders.columns[2].comment.as_deref(),
        Some("points at [hidden] (see [hidden])")
    );
    assert_eq!(v.doc.areas["a"].label, "[hidden] staging");
    assert_eq!(
        v.doc.tables[&public("orders")].note.as_deref(),
        Some("[hidden] rows moved")
    );
    // A hidden internal.users beside a visible public.users: only the
    // qualified hidden name is replaced.
    assert_eq!(
        v.schema.tables[&public("users")].comment.as_deref(),
        Some("mirrors [hidden] nightly; users are people")
    );
    assert_eq!(HIDDEN, "[hidden]");
}

#[test]
fn the_callers_data_is_untouched_and_the_projection_is_deterministic() {
    let (s, d) = case();
    let (s0, d0) = (s.clone(), d.clone());
    let a = project_visible(&s, &d);
    assert_eq!((&s, &d), (&s0, &d0));
    let b = project_visible(&s, &d);
    assert_eq!(a.schema, b.schema);
    assert_eq!(a.doc, b.doc);
}

#[test]
fn ae7_no_hidden_table_name_reaches_the_svg() {
    let v = project();
    let svg = export_svg(
        &v.schema,
        &v.doc,
        &SvgOptions {
            hooks: true,
            ..SvgOptions::default()
        },
    );
    for name in ["secrets", "audit", "legacy", "internal.users", "keep out"] {
        assert!(!svg.contains(name), "{name} in the SVG");
    }
}

#[test]
fn nothing_hidden_changes_nothing() {
    let mut s = SchemaModel::new();
    let mut t = table(public("a"), &["id"]);
    t.comment = Some("about a".into());
    s.insert_table(t);
    let mut d = DiagramDoc::new("plain-sql", None);
    d.tables.insert(public("a"), TableLayout::at(0, 0));
    let v = project_visible(&s, &d);
    assert_eq!(v.schema, s);
    assert_eq!(v.doc, d);
}
