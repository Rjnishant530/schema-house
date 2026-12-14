//! U11 new-migration flow: rebuild → diff preview (explicit renames from the
//! new units only) → apply with the injected placer → both files saved.
//! AE3 (drop + add with index), AE4 (explicit rename keeps layout).

mod common;

use std::collections::BTreeMap;

use common::*;
use sh_model::{
    AcceptedChanges, DiagramDoc, GridPlacer, Placer, QualifiedName, RenameSource, SchemaModel,
    TableLayout,
};
use sh_project::{ParseOnlyPolicy, ProjectState, TrustPrefs, prepare_update};

fn users() -> sh_model::Table {
    table("public", "users", &["id", "email", "name"])
}

fn legacy() -> sh_model::Table {
    table("public", "legacy_sessions", &["id", "token"])
}

fn orders() -> sh_model::Table {
    with_fk(
        table("public", "orders", &["id", "user_id"]),
        "user_id",
        qn("public", "users"),
    )
}

/// A placer that records what it was asked to place.
struct Recording(std::cell::RefCell<Vec<QualifiedName>>);

impl Placer for Recording {
    fn place(
        &self,
        new_tables: &[QualifiedName],
        doc: &DiagramDoc,
        schema: &SchemaModel,
    ) -> BTreeMap<QualifiedName, (i32, i32)> {
        self.0.borrow_mut().extend(new_tables.iter().cloned());
        GridPlacer::default().place(new_tables, doc, schema)
    }
}

/// A built and trusted project with users, orders, legacy_sessions, with a
/// hand-arranged layout.
fn arranged(initial: SchemaModel) -> (TempProject, TrustPrefs, DiagramDoc) {
    let p = TempProject::with_files(&[
        (".env", "DATABASE_URL=postgres://u:secret@h/db\n"),
        (
            "db/migrations/20240101000000_init.sql",
            &mig("CREATE TABLE users (id int);"),
        ),
    ]);
    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    prefs.trust_folder(o.project.key());
    let mut status = o.status;
    status.reclassify(&o.project, &prefs);
    let result = fake_build(&o.project, &status, &prefs, initial);
    let saved = o
        .project
        .save_first_build(
            None,
            &result,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    let mut doc = saved.doc;
    doc.areas.insert(
        "core".into(),
        sh_model::Area {
            x: -50,
            y: -50,
            w: 900,
            h: 600,
            label: "Core".into(),
            color: None,
        },
    );
    let mut u = TableLayout::at(100, 200);
    u.color = Some("#ff0000".into());
    u.area = Some("core".into());
    u.note = Some("people".into());
    doc.tables.insert(qn("public", "users"), u);
    doc.tables
        .insert(qn("public", "orders"), TableLayout::at(500, 200));
    o.project.save_diagram(&doc).unwrap();
    (p, prefs, doc)
}

#[test]
fn ae3_new_migration_drops_one_table_and_adds_one_with_an_index() {
    let (p, prefs, doc) = arranged(schema_of(vec![users(), orders(), legacy()]));
    p.add_migration(
        "20240201000000_audit.sql",
        "DROP TABLE legacy_sessions;\nCREATE TABLE audit_log (id int, user_id int);\nCREATE INDEX audit_user_idx ON audit_log (user_id);",
    );
    let o = p.open(&prefs);
    assert!(matches!(o.status.state, ProjectState::NewMigrations(_)));

    let audit = with_index(
        with_fk(
            table("public", "audit_log", &["id", "user_id"]),
            "user_id",
            qn("public", "users"),
        ),
        "audit_user_idx",
        "user_id",
    );
    let result = fake_build(
        &o.project,
        &o.status,
        &prefs,
        schema_of(vec![users(), orders(), audit]),
    );
    let old = o.status.snapshot.clone().unwrap();
    let preview = prepare_update(&old, &result, &o.status.units);
    assert_eq!(
        preview.changes.removed_tables,
        vec![qn("public", "legacy_sessions")]
    );
    assert_eq!(
        preview.changes.added_tables,
        vec![qn("public", "audit_log")]
    );
    assert!(preview.changes.rename_candidates.is_empty());
    assert_eq!(preview.summary.counts.tables_added, 1);
    assert_eq!(preview.summary.counts.tables_removed, 1);
    // The added table's index is part of the added table (one added index).
    let added = result.schema.table(&qn("public", "audit_log")).unwrap();
    assert_eq!(added.indexes.len(), 1);

    let placer = Recording(Default::default());
    let saved = o
        .project
        .save_update(
            o.status.doc.as_ref().unwrap(),
            &preview,
            &preview.suggested,
            &placer,
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    assert!(saved.report.saved());
    assert_eq!(*placer.0.borrow(), vec![qn("public", "audit_log")]);
    assert!(
        !saved
            .doc
            .tables
            .contains_key(&qn("public", "legacy_sessions"))
    );
    assert!(saved.doc.tables.contains_key(&qn("public", "audit_log")));
    // No other table moved.
    for t in ["users", "orders"] {
        assert_eq!(
            saved.doc.tables[&qn("public", t)],
            doc.tables[&qn("public", t)]
        );
    }
    // Both files updated; reopening is in sync.
    assert_eq!(p.open(&prefs).status.state, ProjectState::InSync);
}

#[test]
fn ae4_explicit_rename_in_a_new_migration_is_suggested_and_keeps_the_layout() {
    let (p, prefs, doc) = arranged(schema_of(vec![users(), orders()]));
    p.add_migration(
        "20240201000000_rename.sql",
        "ALTER TABLE users RENAME TO accounts;",
    );
    let o = p.open(&prefs);

    // The new table has few columns in common, so only the explicit
    // statement can propose the rename.
    let accounts = table("public", "accounts", &["id", "login"]);
    let result = fake_build(
        &o.project,
        &o.status,
        &prefs,
        schema_of(vec![accounts, orders()]),
    );
    let old = o.status.snapshot.clone().unwrap();
    let preview = prepare_update(&old, &result, &o.status.units);
    let [cand] = preview.changes.rename_candidates.as_slice() else {
        panic!("{:?}", preview.changes.rename_candidates)
    };
    assert_eq!(
        (cand.from.clone(), cand.to.clone()),
        (qn("public", "users"), qn("public", "accounts"))
    );
    assert_eq!(cand.source, RenameSource::Explicit);
    assert!(
        preview.suggested.is_rename_accepted(&cand.from, &cand.to),
        "pre-checked"
    );
    assert!(
        preview
            .summary
            .lines
            .iter()
            .any(|l| l.contains("Rename table"))
    );

    let saved = o
        .project
        .save_update(
            o.status.doc.as_ref().unwrap(),
            &preview,
            &preview.suggested,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    let kept = &saved.doc.tables[&qn("public", "accounts")];
    assert_eq!(kept, &doc.tables[&qn("public", "users")]);
    assert_eq!(kept.color.as_deref(), Some("#ff0000"));
    assert_eq!(kept.area.as_deref(), Some("core"));
    assert_eq!(kept.note.as_deref(), Some("people"));
    assert!(!saved.doc.tables.contains_key(&qn("public", "users")));
}

#[test]
fn renames_in_already_applied_units_are_not_suggested_again() {
    let (p, prefs, _) = arranged(schema_of(vec![users(), orders()]));
    // An applied unit (in built_from) with a rename statement doesn't count:
    // only new units are scanned.
    let o = p.open(&prefs);
    let old = o.status.snapshot.clone().unwrap();
    let units = vec![sh_sources::MigrationUnit::new(
        "20240101000000",
        "20240101000000_init.sql",
        "x",
        "ALTER TABLE users RENAME TO accounts;",
        true,
    )];
    // Same id but different content = edited → it IS new content.
    assert_eq!(sh_project::new_units(&old, &units).len(), 1);
    assert!(sh_project::new_units(&old, &o.status.units).is_empty());
    assert!(
        sh_project::explicit_renames_in(&old, &o.status.units, sh_model::Dialect::PostgreSql)
            .is_empty()
    );
}

#[test]
fn declining_a_suggested_rename_drops_and_places() {
    let (p, prefs, _) = arranged(schema_of(vec![users(), orders()]));
    p.add_migration(
        "20240201000000_rename.sql",
        "ALTER TABLE users RENAME TO accounts;",
    );
    let o = p.open(&prefs);
    let result = fake_build(
        &o.project,
        &o.status,
        &prefs,
        schema_of(vec![table("public", "accounts", &["id"]), orders()]),
    );
    let preview = prepare_update(
        o.status.snapshot.as_ref().unwrap(),
        &result,
        &o.status.units,
    );
    let saved = o
        .project
        .save_update(
            o.status.doc.as_ref().unwrap(),
            &preview,
            &AcceptedChanges::none(),
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    assert!(saved.doc.tables[&qn("public", "accounts")].color.is_none());
}
