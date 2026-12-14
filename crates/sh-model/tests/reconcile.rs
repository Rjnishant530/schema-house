//! U3: applying an accepted change set to a diagram document (R16, KTD8,
//! KTD11).

mod common;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use common::{model, qn, table};
use proptest::prelude::*;
use sh_model::{
    AcceptedChanges, Area, ChangeSet, Column, DiagramDoc, Dialect, FkAction, ForeignKey,
    GridPlacer, Index, Note, Placer, QualifiedName, SchemaModel, Suppression, SuppressionKey,
    Table, TableLayout, Viewpoint, ViewpointTable, diff, reconcile,
};

fn p(name: &str) -> QualifiedName {
    qn("public", name)
}

/// A test placer: puts the i-th requested table at (5000 + 300 i, 7000) and
/// records every call.
#[derive(Default)]
struct FixedPlacer {
    calls: RefCell<Vec<Vec<QualifiedName>>>,
    saw_in_schema: RefCell<Vec<bool>>,
}

impl Placer for FixedPlacer {
    fn place(
        &self,
        new_tables: &[QualifiedName],
        doc: &DiagramDoc,
        schema: &SchemaModel,
    ) -> BTreeMap<QualifiedName, (i32, i32)> {
        self.calls.borrow_mut().push(new_tables.to_vec());
        for t in new_tables {
            assert!(doc.table(t).is_none(), "placer asked for a placed table");
            self.saw_in_schema
                .borrow_mut()
                .push(schema.table(t).is_some());
        }
        new_tables
            .iter()
            .enumerate()
            .map(|(i, t)| (t.clone(), (5000 + 300 * i as i32, 7000)))
            .collect()
    }
}

fn old_schema() -> SchemaModel {
    model(vec![
        table("users", &["id", "email", "name"]),
        table("orders", &["id", "user_id", "total"]),
        table("legacy_sessions", &["id", "user_id", "token"]),
    ])
}

fn doc() -> DiagramDoc {
    let mut doc = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    doc.tables.insert(
        p("users"),
        TableLayout {
            x: 10,
            y: 20,
            collapsed: true,
            color: Some("#f80".into()),
            hidden: false,
            area: Some("core".into()),
            note: Some("Everyone who logs in".into()),
            suppress: BTreeMap::new(),
        },
    );
    doc.tables.insert(p("orders"), TableLayout::at(400, 20));
    doc.tables.insert(
        p("legacy_sessions"),
        TableLayout {
            area: Some("legacy".into()),
            ..TableLayout::at(800, 20)
        },
    );
    doc.areas.insert(
        "core".into(),
        Area {
            x: 0,
            y: 0,
            w: 700,
            h: 300,
            label: "Core".into(),
            color: None,
        },
    );
    doc.areas.insert(
        "legacy".into(),
        Area {
            x: 780,
            y: 0,
            w: 300,
            h: 300,
            label: "Legacy".into(),
            color: Some("#999".into()),
        },
    );
    let note = |tables: &[&str], text: &str| Note {
        x: 0,
        y: 500,
        w: 100,
        h: 50,
        color: None,
        tables: tables.iter().map(|t| p(t)).collect(),
        text: text.into(),
    };
    doc.notes
        .insert("n_legacy".into(), note(&["legacy_sessions"], "drop soon"));
    doc.notes.insert(
        "n_both".into(),
        note(&["legacy_sessions", "users"], "sessions belong to users"),
    );
    doc.notes
        .insert("n_free".into(), note(&[], "free-standing"));
    doc.notes.insert("n_users".into(), note(&["users"], "PII"));
    doc
}

fn ae3_new_schema() -> SchemaModel {
    let mut new = old_schema();
    new.tables.remove(&p("legacy_sessions"));
    new.insert_table(table("audit_log", &["id", "user_id", "action", "at"]));
    new
}

/// AE3: the dropped table leaves, the added table is placed, nothing else moves.
#[test]
fn ae3_reconcile_keeps_everything_else() {
    let old = old_schema();
    let new = ae3_new_schema();
    let cs = diff(&old, &new, &[]);
    let placer = FixedPlacer::default();
    let before = doc();
    let out = reconcile(
        &before,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &new,
        &placer,
    );

    assert!(out.table(&p("legacy_sessions")).is_none());
    assert_eq!(
        out.table(&p("audit_log")),
        Some(&TableLayout::at(5000, 7000))
    );
    assert_eq!(out.table(&p("users")), before.table(&p("users")));
    assert_eq!(out.table(&p("orders")), before.table(&p("orders")));
    assert_eq!(out.tables.len(), 3);

    assert_eq!(*placer.calls.borrow(), vec![vec![p("audit_log")]]);
    assert_eq!(*placer.saw_in_schema.borrow(), vec![true]);

    // Areas are never deleted, even the now-empty "legacy" one.
    assert_eq!(out.areas, before.areas);
    // Notes: only-dropped note removed; shared note loses the dropped table.
    assert!(!out.notes.contains_key("n_legacy"));
    assert_eq!(out.notes["n_both"].tables, BTreeSet::from([p("users")]));
    assert_eq!(out.notes["n_free"], before.notes["n_free"]);
    assert_eq!(out.notes["n_users"], before.notes["n_users"]);
    // The source and schema settings are untouched.
    assert_eq!(out.source, before.source);
    assert_eq!(out.schemas, before.schemas);
}

/// AE4: an accepted rename keeps position, color, area and note.
#[test]
fn ae4_rename_keeps_layout_and_annotations() {
    let old = old_schema();
    let mut new = old_schema();
    let mut accounts = new.tables.remove(&p("users")).unwrap();
    accounts.name = p("accounts");
    new.insert_table(accounts);
    let cs = diff(&old, &new, &[(p("users"), p("accounts"))]);
    let placer = FixedPlacer::default();
    let before = doc();
    let out = reconcile(
        &before,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &new,
        &placer,
    );

    assert!(out.table(&p("users")).is_none());
    assert_eq!(out.table(&p("accounts")), before.table(&p("users")));
    assert!(placer.calls.borrow().is_empty());
    assert_eq!(out.notes["n_users"].tables, BTreeSet::from([p("accounts")]));
    assert_eq!(
        out.notes["n_both"].tables,
        BTreeSet::from([p("accounts"), p("legacy_sessions")])
    );
    assert_eq!(out.table(&p("orders")), before.table(&p("orders")));
}

#[test]
fn rejected_rename_is_a_drop_plus_an_add() {
    let old = old_schema();
    let mut new = old_schema();
    let mut accounts = new.tables.remove(&p("users")).unwrap();
    accounts.name = p("accounts");
    new.insert_table(accounts);
    let cs = diff(&old, &new, &[(p("users"), p("accounts"))]);
    let placer = FixedPlacer::default();
    let out = reconcile(&doc(), &cs, &AcceptedChanges::none(), &new, &placer);
    assert!(out.table(&p("users")).is_none());
    assert_eq!(
        out.table(&p("accounts")),
        Some(&TableLayout::at(5000, 7000))
    );
    assert!(!out.notes.contains_key("n_users"));
}

#[test]
fn heuristic_rename_is_applied_when_accepted() {
    let c: Vec<String> = (0..10).map(|i| format!("c{i}")).collect();
    let refs: Vec<&str> = c.iter().map(String::as_str).collect();
    let old = model(vec![table("customer", &refs)]);
    let mut new_refs = refs.clone();
    new_refs[9] = "extra";
    let new = model(vec![table("customers", &new_refs)]);
    let cs = diff(&old, &new, &[]);
    let mut d = DiagramDoc::new("dbmate", None);
    d.tables.insert(p("customer"), TableLayout::at(-5, 9));
    let out = reconcile(
        &d,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &new,
        &FixedPlacer::default(),
    );
    assert_eq!(out.table(&p("customers")), Some(&TableLayout::at(-5, 9)));
    assert_eq!(out.tables.len(), 1);
}

#[test]
fn empty_change_set_is_byte_identical() {
    let before = doc();
    let text = before.to_toml_string();
    let cs = diff(&old_schema(), &old_schema(), &[]);
    assert!(cs.is_empty());
    let placer = FixedPlacer::default();
    let out = reconcile(
        &before,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &old_schema(),
        &placer,
    );
    assert_eq!(out.to_toml_string(), text);
    assert!(placer.calls.borrow().is_empty());

    // A literally empty ChangeSet too.
    let out = reconcile(
        &before,
        &ChangeSet::default(),
        &AcceptedChanges::none(),
        &old_schema(),
        &placer,
    );
    assert_eq!(out.to_toml_string(), text);
}

#[test]
fn column_rename_does_not_move_the_table() {
    let old = old_schema();
    let mut new = old_schema();
    new.table_mut(&p("users")).unwrap().columns[2].name = "full_name".into();
    let cs = diff(&old, &new, &[]);
    assert_eq!(cs.changed_tables.len(), 1);
    let before = doc();
    let out = reconcile(
        &before,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &new,
        &FixedPlacer::default(),
    );
    assert_eq!(out.to_toml_string(), before.to_toml_string());
}

/// A table arranged on another branch and merged keeps its entry.
#[test]
fn added_table_with_existing_entry_keeps_it() {
    let new = ae3_new_schema();
    let cs = diff(&old_schema(), &new, &[]);
    let mut before = doc();
    let merged = TableLayout {
        color: Some("#123456".into()),
        area: Some("core".into()),
        note: Some("from feature branch".into()),
        ..TableLayout::at(-300, 1200)
    };
    before.tables.insert(p("audit_log"), merged.clone());
    let placer = FixedPlacer::default();
    let out = reconcile(
        &before,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &new,
        &placer,
    );
    assert_eq!(out.table(&p("audit_log")), Some(&merged));
    assert!(placer.calls.borrow().is_empty());
}

#[test]
fn dropped_only_member_leaves_empty_area() {
    let new = ae3_new_schema();
    let cs = diff(&old_schema(), &new, &[]);
    let out = reconcile(
        &doc(),
        &cs,
        &AcceptedChanges::none(),
        &new,
        &FixedPlacer::default(),
    );
    assert!(out.areas.contains_key("legacy"));
    assert!(
        out.tables
            .values()
            .all(|t| t.area.as_deref() != Some("legacy"))
    );
}

#[test]
fn invalid_accepted_renames_are_ignored() {
    let new = ae3_new_schema();
    let cs = diff(&old_schema(), &new, &[]);
    // `orders` was not removed; `users` was not added.
    let accepted = AcceptedChanges::none()
        .with_rename(p("orders"), p("audit_log"))
        .with_rename(p("legacy_sessions"), p("users"));
    let before = doc();
    let out = reconcile(&before, &cs, &accepted, &new, &FixedPlacer::default());
    assert_eq!(out.table(&p("orders")), before.table(&p("orders")));
    assert_eq!(out.table(&p("users")), before.table(&p("users")));
    assert_eq!(
        out.table(&p("audit_log")),
        Some(&TableLayout::at(5000, 7000))
    );
}

#[test]
fn conflicting_accepted_renames_use_each_table_once() {
    let cs = ChangeSet {
        removed_tables: vec![p("a"), p("b")],
        added_tables: vec![p("x")],
        ..ChangeSet::default()
    };
    let accepted = AcceptedChanges::none()
        .with_rename(p("a"), p("x"))
        .with_rename(p("b"), p("x"));
    assert_eq!(accepted.effective_renames(&cs), vec![(p("a"), p("x"))]);
    let mut d = DiagramDoc::new("dbmate", None);
    d.tables.insert(p("a"), TableLayout::at(1, 1));
    d.tables.insert(p("b"), TableLayout::at(2, 2));
    let out = reconcile(
        &d,
        &cs,
        &accepted,
        &SchemaModel::new(),
        &FixedPlacer::default(),
    );
    assert_eq!(out.tables.len(), 1);
    assert_eq!(out.table(&p("x")), Some(&TableLayout::at(1, 1)));
}

/// A placer that returns positions for the wrong tables and out-of-range
/// coordinates.
struct SloppyPlacer;

impl Placer for SloppyPlacer {
    fn place(
        &self,
        new_tables: &[QualifiedName],
        _doc: &DiagramDoc,
        _schema: &SchemaModel,
    ) -> BTreeMap<QualifiedName, (i32, i32)> {
        let mut out = BTreeMap::new();
        out.insert(p("orders"), (0, 0)); // existing table: must be ignored
        out.insert(new_tables[0].clone(), (i32::MAX, i32::MIN));
        out
    }
}

#[test]
fn placer_output_is_sanitized() {
    let mut new = ae3_new_schema();
    new.insert_table(table("zz_more", &["id"]));
    let cs = diff(&old_schema(), &new, &[]);
    let before = doc();
    let out = reconcile(&before, &cs, &AcceptedChanges::none(), &new, &SloppyPlacer);
    assert_eq!(out.table(&p("orders")), before.table(&p("orders")));
    assert_eq!(
        out.table(&p("audit_log")),
        Some(&TableLayout::at(
            sh_model::limits::COORD_MAX,
            sh_model::limits::COORD_MIN
        ))
    );
    // The omitted table falls back to the grid placer.
    assert!(out.table(&p("zz_more")).is_some());
}

#[test]
fn grid_placer_places_right_of_everything_deterministically() {
    let schema = ae3_new_schema();
    let placer = GridPlacer::default();

    let empty = DiagramDoc::new("dbmate", None);
    let pos = placer.place(&[p("audit_log"), p("orders")], &empty, &schema);
    assert_eq!(pos[&p("audit_log")], (0, 0));
    assert_eq!(pos[&p("orders")].0, 0);
    assert!(pos[&p("orders")].1 > 0);

    let d = doc();
    let pos = placer.place(&[p("audit_log")], &d, &schema);
    let (x, y) = pos[&p("audit_log")];
    let right_of_tables = d.tables.values().map(|t| t.x).max().unwrap() + placer.table_width;
    let right_of_areas = d.areas.values().map(|a| a.x + a.w).max().unwrap();
    assert!(x > right_of_tables && x > right_of_areas, "x = {x}");
    assert_eq!(y, 0, "top of the bounding box");
    assert_eq!(pos, placer.place(&[p("audit_log")], &d, &schema));
}

#[test]
fn grid_placer_wraps_into_columns() {
    let placer = GridPlacer {
        max_per_column: 2,
        ..GridPlacer::default()
    };
    let names = [p("a"), p("b"), p("c")];
    let pos = placer.place(&names, &DiagramDoc::new("x", None), &SchemaModel::new());
    assert_eq!(pos[&p("a")].0, pos[&p("b")].0);
    assert!(pos[&p("c")].0 > pos[&p("a")].0);
    assert_eq!(pos[&p("c")].1, pos[&p("a")].1);
}

// ---------------------------------------------------------------------------
// Property: for random change sets, no table that is neither removed nor
// renamed ever changes its layout.

const POOL: usize = 16;

fn pool(i: usize) -> QualifiedName {
    qn(
        if i.is_multiple_of(3) { "s" } else { "public" },
        &format!("t{i}"),
    )
}

fn pick(mask: &[bool]) -> Vec<QualifiedName> {
    mask.iter()
        .enumerate()
        .filter(|(_, b)| **b)
        .map(|(i, _)| pool(i))
        .collect()
}

proptest! {
    #[test]
    fn untouched_tables_never_move(
        entries in prop::collection::vec(
            prop::option::of((-5000i32..5000, -5000i32..5000, any::<bool>())),
            POOL,
        ),
        removed_mask in prop::collection::vec(any::<bool>(), POOL),
        added_mask in prop::collection::vec(any::<bool>(), POOL),
        accepted_pairs in prop::collection::vec((0..POOL, 0..POOL), 0..8),
        note_members in prop::collection::vec(
            prop::collection::btree_set(0..POOL, 0..4),
            0..5,
        ),
    ) {
        let mut d = DiagramDoc::new("dbmate", None);
        for (i, e) in entries.iter().enumerate() {
            if let Some((x, y, colored)) = e {
                let mut l = TableLayout::at(*x, *y);
                if *colored {
                    l.color = Some("#abc".into());
                    l.area = Some("a".into());
                }
                d.tables.insert(pool(i), l);
            }
        }
        d.areas.insert("a".into(), Area { x: 0, y: 0, w: 10, h: 10, label: "A".into(), color: None });
        for (i, members) in note_members.iter().enumerate() {
            d.notes.insert(format!("n{i}"), Note {
                tables: members.iter().map(|m| pool(*m)).collect(),
                text: "t".into(),
                ..Note::default()
            });
        }

        let cs = ChangeSet {
            removed_tables: pick(&removed_mask),
            added_tables: pick(&added_mask),
            ..ChangeSet::default()
        };
        let mut accepted = AcceptedChanges::none();
        for (a, b) in &accepted_pairs {
            accepted.set_rename(pool(*a), pool(*b), true);
        }
        let renames = accepted.effective_renames(&cs);

        let mut schema = SchemaModel::new();
        for t in &cs.added_tables {
            let mut table = Table::new(t.clone());
            table.columns.push(Column::new("id", "int"));
            schema.insert_table(table);
        }

        let out = reconcile(&d, &cs, &accepted, &schema, &GridPlacer::default());
        let removed: BTreeSet<_> = cs.removed_tables.iter().cloned().collect();
        let renamed_from: BTreeSet<_> = renames.iter().map(|(f, _)| f.clone()).collect();

        for (name, layout) in &d.tables {
            if !removed.contains(name) {
                prop_assert_eq!(out.tables.get(name), Some(layout), "{} moved", name);
            }
        }
        for name in &removed {
            if !cs.added_tables.contains(name) {
                prop_assert!(!out.tables.contains_key(name), "{} kept", name);
            }
        }
        for (from, to) in &renames {
            if !removed.contains(to) {
                if let Some(l) = d.tables.get(to) {
                    prop_assert_eq!(out.tables.get(to), Some(l));
                } else if let Some(l) = d.tables.get(from) {
                    prop_assert_eq!(out.tables.get(to), Some(l));
                }
            }
        }
        for name in &cs.added_tables {
            prop_assert!(out.tables.contains_key(name), "{} not placed", name);
        }
        for name in out.tables.keys() {
            prop_assert!(
                d.tables.contains_key(name) || cs.added_tables.contains(name),
                "{} appeared from nowhere", name
            );
            prop_assert!(!renamed_from.contains(name) || cs.added_tables.contains(name));
        }
        prop_assert_eq!(&out.areas, &d.areas);
        for (id, note) in &out.notes {
            let orig = &d.notes[id];
            prop_assert_eq!((note.x, note.y, &note.text), (orig.x, orig.y, &orig.text));
            prop_assert!(orig.tables.is_empty() || !note.tables.is_empty());
        }
    }
}

// ---- suppressions (schema-lint plan U2, R15) ------------------------------

fn sup(reason: &str) -> Suppression {
    Suppression {
        reason: reason.into(),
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

fn fk(cols: &[&str], to: &str) -> ForeignKey {
    ForeignKey {
        name: None,
        columns: cols.iter().map(|c| c.to_string()).collect(),
        referenced_table: p(to),
        referenced_columns: vec!["id".into(); cols.len()],
        on_delete: FkAction::NoAction,
        on_update: FkAction::NoAction,
    }
}

/// AE6: a suppression moves with an accepted rename and leaves with a drop.
#[test]
fn ae6_suppression_follows_a_rename_and_leaves_with_a_drop() {
    let old = model(vec![table("audit_events", &["id", "action", "at"])]);
    let renamed = model(vec![table("audit_log", &["id", "action", "at"])]);
    let mut before = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    let mut layout = TableLayout::at(30, 40);
    layout
        .suppress
        .insert(SuppressionKey::table("no-primary-key"), sup("Append-only."));
    before.tables.insert(p("audit_events"), layout.clone());

    let cs = diff(&old, &renamed, &[(p("audit_events"), p("audit_log"))]);
    let out = reconcile(
        &before,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &renamed,
        &FixedPlacer::default(),
    );
    assert!(out.table(&p("audit_events")).is_none());
    assert_eq!(out.table(&p("audit_log")), Some(&layout));

    let gone = model(vec![]);
    let cs = diff(&renamed, &gone, &[]);
    let out = reconcile(
        &out,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &gone,
        &FixedPlacer::default(),
    );
    assert!(out.tables.is_empty());
    assert!(!out.to_toml_string().contains("suppress"));
}

#[test]
fn rename_onto_an_existing_entry_keeps_its_layout_and_adds_the_sources_suppressions() {
    let old = model(vec![table("audit_events", &["id", "action", "at"])]);
    let new = model(vec![table("audit_log", &["id", "action", "at"])]);
    let mut before = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    let mut source = TableLayout::at(30, 40);
    source
        .suppress
        .insert(SuppressionKey::table("no-primary-key"), sup("from source"));
    source.suppress.insert(
        SuppressionKey::table("isolated-table"),
        sup("source reason"),
    );
    before.tables.insert(p("audit_events"), source);
    let mut target = TableLayout::at(-500, 900);
    target.color = Some("#123".into());
    target.suppress.insert(
        SuppressionKey::table("isolated-table"),
        sup("target reason"),
    );
    before.tables.insert(p("audit_log"), target.clone());

    let cs = diff(&old, &new, &[(p("audit_events"), p("audit_log"))]);
    let out = reconcile(
        &before,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &new,
        &FixedPlacer::default(),
    );
    let got = out.table(&p("audit_log")).unwrap();
    assert_eq!(
        (got.x, got.y, got.color.as_deref()),
        (-500, 900, Some("#123"))
    );
    assert_eq!(
        got.suppress,
        BTreeMap::from([
            (
                SuppressionKey::table("isolated-table"),
                sup("target reason")
            ),
            (SuppressionKey::table("no-primary-key"), sup("from source")),
        ])
    );
    assert_eq!(out.tables.len(), 1);
}

fn indexed_schema(indexes: &[(&str, &[&str])], fks: &[&[&str]]) -> SchemaModel {
    let mut orders = table("orders", &["id", "user_id", "tenant_id", "total"]);
    orders.indexes = indexes.iter().map(|(n, c)| index(n, c)).collect();
    orders.foreign_keys = fks.iter().map(|c| fk(c, "users")).collect();
    let mut users = table("users", &["id"]);
    users.indexes = vec![index("idx_users_id", &["id"])];
    model(vec![orders, users])
}

#[test]
fn suppressions_whose_object_a_changed_table_lost_are_pruned() {
    let old = indexed_schema(
        &[("idx_x", &["user_id"]), ("idx_y", &["tenant_id"])],
        &[&["user_id"], &["tenant_id", "user_id"]],
    );
    let mut before = doc();
    let orders = before.tables.get_mut(&p("orders")).unwrap();
    for key in [
        SuppressionKey::index("redundant-index", "idx_x"),
        SuppressionKey::index("redundant-index", "idx_y"),
        SuppressionKey::columns("fk-without-index", ["user_id"]),
        SuppressionKey::columns("fk-type-mismatch", ["tenant_id", "user_id"]),
        SuppressionKey::table("no-primary-key"),
        SuppressionKey::table("future-rule"),
    ] {
        orders.suppress.insert(key, sup(""));
    }
    // A stale suppression on a table the change set does not touch stays.
    before.tables.get_mut(&p("users")).unwrap().suppress.insert(
        SuppressionKey::index("redundant-index", "idx_gone"),
        sup(""),
    );

    // idx_x is dropped; the composite FK's columns are reordered.
    let new = indexed_schema(
        &[("idx_y", &["tenant_id"])],
        &[&["user_id"], &["user_id", "tenant_id"]],
    );
    let cs = diff(&old, &new, &[]);
    assert_eq!(cs.changed_tables.len(), 1);
    let out = reconcile(
        &before,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &new,
        &FixedPlacer::default(),
    );
    let kept: BTreeSet<_> = out.tables[&p("orders")].suppress.keys().cloned().collect();
    assert_eq!(
        kept,
        BTreeSet::from([
            SuppressionKey::columns("fk-without-index", ["user_id"]),
            SuppressionKey::table("future-rule"),
            SuppressionKey::table("no-primary-key"),
            SuppressionKey::index("redundant-index", "idx_y"),
        ])
    );
    assert_eq!(out.tables[&p("users")], before.tables[&p("users")]);
    // Nothing but the suppressions changed.
    let mut expected = before.clone();
    expected.tables.get_mut(&p("orders")).unwrap().suppress =
        out.tables[&p("orders")].suppress.clone();
    assert_eq!(out, expected);
}

#[test]
fn empty_change_set_keeps_suppressions_and_rule_switches() {
    let mut before = doc();
    before.lint.disabled_rules.insert("isolated-table".into());
    before
        .tables
        .get_mut(&p("orders"))
        .unwrap()
        .suppress
        .insert(
            SuppressionKey::index("redundant-index", "idx_gone"),
            sup("x"),
        );
    let out = reconcile(
        &before,
        &ChangeSet::default(),
        &AcceptedChanges::none(),
        &old_schema(),
        &FixedPlacer::default(),
    );
    assert_eq!(out, before);
}

// ---- viewpoints (focus-views plan U3, R17) ---------------------------------

/// [`doc`] plus Billing holding `users`, `legacy_sessions` and `orders`,
/// and Legacy holding only `legacy_sessions`.
fn viewpoint_doc() -> DiagramDoc {
    let mut d = doc();
    let vp = |name: &str, members: &[(&str, i32, i32)]| Viewpoint {
        name: name.into(),
        tables: members
            .iter()
            .map(|&(t, x, y)| (p(t), ViewpointTable::at(x, y)))
            .collect(),
    };
    d.viewpoints.insert(
        "billing-3f9a".into(),
        vp(
            "Billing",
            &[("users", 1, 2), ("legacy_sessions", 3, 4), ("orders", 5, 6)],
        ),
    );
    d.viewpoints.insert(
        "legacy-0001".into(),
        vp("Legacy", &[("legacy_sessions", 7, 8)]),
    );
    d
}

/// AE5: `users` renamed to `accounts`, `legacy_sessions` dropped, `audit_log`
/// added.
fn ae5_new_schema() -> SchemaModel {
    let mut new = ae3_new_schema();
    let mut accounts = new.tables.remove(&p("users")).unwrap();
    accounts.name = p("accounts");
    new.insert_table(accounts);
    new
}

/// AE5: a renamed member keeps its place, a dropped one leaves, an added
/// table is not added; a viewpoint whose members all left stays, empty.
#[test]
fn ae5_viewpoints_follow_renames_and_drops_and_never_gain_tables() {
    let new = ae5_new_schema();
    let cs = diff(&old_schema(), &new, &[(p("users"), p("accounts"))]);
    let before = viewpoint_doc();
    let out = reconcile(
        &before,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &new,
        &FixedPlacer::default(),
    );
    let billing = &out.viewpoints["billing-3f9a"];
    assert_eq!(billing.name, "Billing");
    assert_eq!(
        billing.tables,
        BTreeMap::from([
            (p("accounts"), ViewpointTable::at(1, 2)),
            (p("orders"), ViewpointTable::at(5, 6)),
        ])
    );
    let legacy = &out.viewpoints["legacy-0001"];
    assert_eq!(legacy.name, "Legacy");
    assert!(legacy.tables.is_empty());
    // The whole diagram placed audit_log; no viewpoint did.
    assert!(out.table(&p("audit_log")).is_some());
    assert!(
        out.viewpoints
            .values()
            .all(|v| !v.tables.contains_key(&p("audit_log")))
    );
}

#[test]
fn a_renamed_member_onto_an_existing_member_keeps_the_existing_position() {
    let mut new = old_schema();
    let mut accounts = new.tables.remove(&p("users")).unwrap();
    accounts.name = p("accounts");
    new.insert_table(accounts);
    let cs = diff(&old_schema(), &new, &[(p("users"), p("accounts"))]);
    let mut before = viewpoint_doc();
    // Merged from another branch: accounts is already in Billing.
    before
        .viewpoints
        .get_mut("billing-3f9a")
        .unwrap()
        .tables
        .insert(p("accounts"), ViewpointTable::at(90, 91));
    let out = reconcile(
        &before,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &new,
        &FixedPlacer::default(),
    );
    let billing = &out.viewpoints["billing-3f9a"].tables;
    assert_eq!(billing[&p("accounts")], ViewpointTable::at(90, 91));
    assert!(!billing.contains_key(&p("users")));
    assert_eq!(billing.len(), 3);
}

#[test]
fn empty_change_set_leaves_viewpoints_byte_identical() {
    let before = viewpoint_doc();
    let text = before.to_toml_string();
    let out = reconcile(
        &before,
        &ChangeSet::default(),
        &AcceptedChanges::none(),
        &old_schema(),
        &FixedPlacer::default(),
    );
    assert_eq!(out.to_toml_string(), text);
    let cs = diff(&old_schema(), &old_schema(), &[]);
    let out = reconcile(
        &before,
        &cs,
        &AcceptedChanges::suggested(&cs),
        &old_schema(),
        &FixedPlacer::default(),
    );
    assert_eq!(out.to_toml_string(), text);
}
